//! Drag and drop. The window owns a drag, whether it has begun on the page in front or comes
//! from another program. The page is told where it is, and gets what is dragged only when the
//! user lets go of it there, see `lean_ipc::drag`.
//!
//! | it begins                | only if                                               |
//! |--------------------------|-------------------------------------------------------|
//! | the page says so         | it is in front and the primary button is down on it   |
//! | files of another program | the system says that they are over the window         |
//!
//! Of a folder the page gets all files in it that are not hidden, as with a field for folders. They
//! are looked for when it is dropped, on a thread, and the page hears of the drop after that.
//!
//! It ends with the button, with Escape, and if another page is in front. Once it is dropped, the
//! pointer and the keyboard are for the pages again, whether or not that has said what it did. Names of files stay
//! here until they are dropped: before, a page hears of their types only.
//!
//! At the upper and the lower end of the page, it scrolls.
//!
//! SEAM: the user sees the first words of what he drags, not the picture that `setDragImage`
//! names. Files that the page has no use for are not opened. What was dragged out of the window
//! cannot come back in.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use lean_ipc::drag::{room_for, Drag, Start, Step, COPY, LINK, MAX_DROPPED, MAX_INSIDE, MOVE};
use lean_ipc::favor::MAX_NAME;
use lean_shell::session::{Command, Cursor, PickedFile};
use lean_style::Url;
use lean_sys::Outgoing;

use super::{Above, Browser};
use crate::input::{Key, Mods};
use crate::page::PageId;
use crate::ui;

/// The page hears of movements at most so often,
const OFTEN: Duration = Duration::from_millis(30);
/// and of a drag that rests as well.
const RESTS: Duration = Duration::from_millis(200);
/// So near to the end of the page area it scrolls (CSS px),
const EDGE: f32 = 36.0;
/// and at most so far between two movements that the page hears of.
const STRIDE: f32 = 24.0;
/// So long a page may take to say what it did with what was dropped.
const PATIENCE: Duration = Duration::from_secs(5);

/// Takes what is dragged out of the window, with what may be done with it. Returns whether that
/// works; then it says later what was done, on any thread.
pub type Outlet = Rc<dyn Fn(&Outgoing, u8, Box<dyn FnOnce(u8) + Send>) -> bool>;

/// What was in the folders, once that is known.
type Found = Arc<Mutex<Option<Vec<PickedFile>>>>;

/// Folders that were dropped are looked through.
struct Search {
    found: Found,
    /// Where and when it was dropped, and on a page of whom.
    at: (f32, f32),
    since: Instant,
    origin: Option<String>,
}

/// The drag that goes on.
struct Going {
    page: PageId,
    /// What is in it, for the drop.
    drag: Drag,
    files: Vec<PickedFile>,
    folders: Vec<PathBuf>,
    search: Option<Search>,
    label: String,
    /// It has begun on the page.
    own: bool,
    mods: Mods,
    /// What the page would do with it, in one bit.
    effect: u8,
    /// The page was told that it is over it, and not that it has left.
    over: bool,
    /// When the page was told of it last, and whether it was moved since.
    told: Instant,
    moved: bool,
    dropped: Option<Instant>,
    /// The system has it, and says here what was done.
    outside: Option<Arc<Mutex<Option<u8>>>>,
}

#[derive(Default)]
pub(super) struct State {
    going: Option<Box<Going>>,
    outlet: Option<Outlet>,
}

impl State {
    /// When there is something to do that nobody wakes the window for.
    pub(super) fn wake_at(&self) -> Option<Instant> {
        let g = self.going.as_ref().filter(|g| g.outside.is_none())?;
        Some(match g.dropped.or(g.search.as_ref().map(|s| s.since)) {
            Some(at) => at + PATIENCE,
            None => g.told + if g.moved { OFTEN } else { RESTS },
        })
    }

    pub(super) fn is_going(&self) -> bool {
        self.going.is_some()
    }

    /// The shape of the pointer.
    pub(super) fn cursor(&self) -> Option<Cursor> {
        let g = self.going.as_ref().filter(|g| g.dropped.is_none() && g.search.is_none())?;
        Some(match g.effect {
            _ if !g.over => Cursor::Grabbing,
            COPY => Cursor::Copy,
            LINK => Cursor::Alias,
            MOVE => Cursor::Grabbing,
            _ => Cursor::NoDrop,
        })
    }
}

/// Whose page this is.
fn origin_of(address: &str) -> Option<String> {
    Url::parse(address).ok().map(|u| u.origin().ascii_serialization())
}

/// How far to scroll at these distances from the upper and the lower end.
fn stride(above: f32, below: f32) -> f32 {
    let near = |far: f32| ((EDGE - far.max(0.0)) / EDGE).max(0.0) * STRIDE;
    // In a very low window both are near.
    if above < below { -near(above) } else { near(below) }
}

impl Browser {
    /// What is dragged out of the window goes there from now on. Without one it stays in it.
    pub fn set_outlet(&mut self, outlet: Option<Outlet>) {
        self.dragging.outlet = outlet;
    }

    /// Whether something is dragged, for tests.
    pub fn is_dragging(&self) -> bool {
        self.dragging.is_going()
    }

    /// A page says that the user drags something of it. `page` is the one in front, if that has
    /// said it.
    pub(super) fn begin_drag(&mut self, page: PageId, in_front: bool, start: Start, now: Instant) {
        self.end_dropped();
        let held = in_front && self.pressed.is_some_and(|p| p.0 == 0) && self.asked().is_none() && !self.dragging.is_going();
        let Start { allowed, items, label, .. } = start;
        if !held {
            let drag = Drag { step: Step::End, allowed, ..Drag::default() };
            return self.tell_dragged(page, drag, Mods::default(), Vec::new());
        }
        let mods = self.pressed.take().map(|p| p.1).unwrap_or_default();
        self.dragging.going = Some(Box::new(Going {
            page,
            drag: Drag { allowed, items, ..Drag::default() },
            files: Vec::new(),
            folders: Vec::new(),
            search: None,
            label,
            own: true,
            mods,
            effect: 0,
            over: false,
            told: now,
            moved: true,
            dropped: None,
            outside: None,
        }));
        self.dirty = true;
        self.go_on_dragging(now);
    }

    /// Sends it to the page, wherever that is.
    fn tell_dragged(&self, page: PageId, drag: Drag, mods: Mods, files: Vec<PickedFile>) {
        let mut all = self.tabs.iter().filter_map(|t| t.shown.as_ref());
        if let Some(s) = all.find(|s| s.page.id == page) {
            s.page.send(Command::Drag { drag: Box::new(drag), mods, files });
        }
    }

    fn drag_step(&self, step: Step) {
        let Some(g) = &self.dragging.going else { return };
        let at = self.page_point();
        let whole = if step == Step::Drop { g.drag.clone() } else { g.drag.hushed() };
        let files = if step == Step::Drop { g.files.clone() } else { Vec::new() };
        self.tell_dragged(g.page, Drag { step, point: (at.x, at.y), effect: g.effect, ..whole }, g.mods, files);
    }

    fn go_on_dragging(&mut self, now: Instant) {
        let inside = self.in_page() && self.asked().is_none();
        let Some(g) = &mut self.dragging.going else { return };
        (g.told, g.moved) = (now, false);
        let (own, was_over) = (g.own, std::mem::replace(&mut g.over, inside));
        if own {
            self.drag_step(Step::Going);
        }
        if inside {
            self.drag_step(Step::Over);
        } else if was_over {
            if let Some(g) = &mut self.dragging.going {
                g.effect = 0;
            }
            self.drag_step(Step::Leave);
        }
    }

    /// The pointer has moved. Returns whether that was for a drag.
    pub(super) fn move_drag(&mut self, now: Instant) -> bool {
        let Some(g) = self.dragging.going.as_mut().filter(|g| g.dropped.is_none()) else { return false };
        if g.outside.is_some() {
            return true;
        }
        // It has been let go of already.
        if g.search.is_some() {
            return false;
        }
        g.moved = true;
        let due = now >= g.told + OFTEN;
        self.dirty = true;
        if !(self.leaves_window() && self.drag_out(now)) && due {
            self.go_on_dragging(now);
            self.scroll_at_edge(now);
        }
        true
    }

    /// Scrolls if it is held at the upper or lower end of the page, and goes on with that.
    fn scroll_at_edge(&mut self, now: Instant) {
        if self.is_covered() || !self.dragging.going.as_ref().is_some_and(|g| g.over && g.dropped.is_none()) {
            return;
        }
        let (top, bottom) = (self.top(), self.size.1 as f32 / self.scale);
        let by = stride(self.pointer.1 - top, bottom - self.pointer.1);
        let old = self.scroll().0;
        if by != 0.0 {
            // Not as with two fingers, which pull at the ends of the page.
            if self.shown_mut().is_some_and(|s| (s.target = None, s.scroll.by(0.0, by)).1) {
                self.after_move(now);
            }
        }
        if self.scroll().0 != old {
            if let Some(g) = &mut self.dragging.going {
                // Something else is under the pointer now.
                g.moved = true;
            }
        }
    }

    fn leaves_window(&self) -> bool {
        let (x, y) = (self.pointer.0 * self.scale, self.pointer.1 * self.scale);
        x < 0.0 || y < 0.0 || x >= self.size.0 as f32 || y >= self.size.1 as f32
    }

    /// What was begun here goes on to other programs. Returns whether there is a way.
    fn drag_out(&mut self, now: Instant) -> bool {
        let (Some(g), Some(outlet)) = (&mut self.dragging.going, self.dragging.outlet.clone()) else { return false };
        if !g.own {
            return false;
        }
        let of = |kind: &str| g.drag.items.iter().find(|i| i.0 == kind).map(|i| i.1.clone()).unwrap_or_default();
        let url = of("text/uri-list").lines().find(|l| !l.starts_with('#')).unwrap_or_default().to_owned();
        // An address that other programs would open is one of the web.
        let url = Some(url).filter(|u| ["http://", "https://", "mailto:"].iter().any(|s| u.starts_with(s))).unwrap_or_default();
        let what = Outgoing { text: of("text/plain"), html: of("text/html"), url };
        let (said, waker) = (Arc::new(Mutex::new(None)), self.waker.clone());
        let later = said.clone();
        let tell = Box::new(move |done: u8| {
            *later.lock().unwrap_or_else(|e| e.into_inner()) = Some(done);
            waker();
        });
        if !outlet(&what, g.drag.allowed & (COPY | LINK), tell) {
            return false;
        }
        g.outside = Some(said);
        // The page hears that it has left.
        self.go_on_dragging(now);
        true
    }

    /// The button came up. Returns whether that was for a drag.
    pub(super) fn drop_drag(&mut self, now: Instant) -> bool {
        let Some(g) = self.dragging.going.as_mut().filter(|g| g.dropped.is_none() && g.search.is_none()) else { return false };
        if g.outside.is_some() {
            return true;
        }
        let folders = std::mem::take(&mut g.folders);
        if !folders.is_empty() {
            self.look_into(folders, now);
            return true;
        }
        self.go_on_dragging(now);
        if self.dragging.going.as_ref().is_some_and(|g| g.over) {
            self.touch(now);
            self.drag_step(Step::Drop);
            if let Some(g) = &mut self.dragging.going {
                (g.over, g.dropped) = (false, Some(now));
            }
            self.dirty = true;
        } else {
            self.end_drag(0);
        }
        true
    }

    /// Looks for the files in what was dropped, which may be many.
    fn look_into(&mut self, folders: Vec<PathBuf>, now: Instant) {
        let found = Found::default();
        let (there, waker) = (found.clone(), self.waker.clone());
        let profile = self.home_profile().path().map(Path::to_owned);
        let begun = std::thread::Builder::new().name("dropped".into()).spawn(move || {
            let mut all = Vec::new();
            for folder in folders {
                let paths = crate::handles::all_in(&folder, MAX_INSIDE.saturating_sub(all.len()), profile.as_deref());
                let inside = PickedFile::all_of(paths).into_iter();
                all.extend(inside.filter(|f| f.within().is_some_and(|w| w.len() <= MAX_NAME)));
            }
            *there.lock().unwrap_or_else(PoisonError::into_inner) = Some(all);
            waker();
        });
        if begun.is_err() {
            return self.end_drag(0);
        }
        let (at, origin) = (self.pointer, origin_of(self.url()));
        if let Some(g) = &mut self.dragging.going {
            g.search = Some(Search { found, at, since: now, origin });
        }
        self.dirty = true;
    }

    /// Goes on with the drop once that is known. Returns whether there was something to wait for.
    fn heed_search(&mut self, now: Instant) -> bool {
        let origin = origin_of(self.url());
        let Some(g) = &mut self.dragging.going else { return false };
        let Some(search) = &g.search else { return false };
        // Another site may be there by now, which the user has not given it to.
        let (at, late) = (search.at, now >= search.since + PATIENCE || search.origin != origin);
        if late {
            self.end_drag(0);
            return true;
        }
        let Some(mut inside) = search.found.lock().unwrap_or_else(PoisonError::into_inner).take() else {
            return true;
        };
        g.search = None;
        g.files.append(&mut inside);
        let named = |f: &PickedFile| f.within().map_or_else(|| f.name().len(), str::len);
        g.files.truncate(room_for(g.files.iter().map(named)));
        if g.files.is_empty() {
            self.end_drag(0);
            return true;
        }
        // The pointer may be somewhere else by now.
        let pointer = std::mem::replace(&mut self.pointer, at);
        self.drop_drag(now);
        self.pointer = pointer;
        true
    }

    /// The next drag does not wait for what a page says of the last one, or for what was in that.
    fn end_dropped(&mut self) {
        if self.dragging.going.as_ref().is_some_and(|g| g.dropped.is_some() || g.search.is_some()) {
            self.end_drag(0);
        }
    }

    /// It is over. `effect` is what was done.
    fn end_drag(&mut self, effect: u8) {
        if let Some(g) = &mut self.dragging.going {
            g.effect = effect;
        }
        let Some((over, own)) = self.dragging.going.as_ref().map(|g| (g.over, g.own)) else { return };
        if over {
            self.drag_step(Step::Leave);
        }
        if own {
            self.drag_step(Step::End);
        }
        self.dragging.going = None;
        self.dirty = true;
    }

    /// A key, or the end of one. Returns whether it was for a drag: until that has ended,
    /// nothing else happens with the keyboard.
    pub(super) fn drag_key(&mut self, key: &Key, mods: Mods, now: Instant) -> bool {
        let Some(g) = self.dragging.going.as_mut().filter(|g| g.dropped.is_none()) else { return false };
        g.mods = mods;
        if *key == Key::Escape && g.outside.is_none() {
            self.end_drag(0);
        } else {
            // What it does with Option held may be something else.
            self.move_drag(now);
        }
        true
    }

    /// The page says what it would do with it, or has done.
    pub(super) fn heed_drag(&mut self, page: PageId, effect: u8, dropped: bool) {
        let Some(g) = self.dragging.going.as_mut().filter(|g| g.page == page) else { return };
        let effect = effect & g.drag.allowed & (COPY | LINK | MOVE);
        if dropped && g.dropped.is_some() {
            self.end_drag(effect);
        } else if !dropped && g.over {
            g.effect = effect;
        }
    }

    /// Goes on with it as time passes.
    pub(super) fn tend_drag(&mut self, now: Instant) {
        let front = self.shown().map(|s| s.page.id);
        let Some(g) = &self.dragging.going else { return };
        if Some(g.page) != front {
            return self.end_drag(0);
        }
        if self.heed_search(now) {
            return;
        }
        let Some(g) = &self.dragging.going else { return };
        if let Some(said) = &g.outside {
            let done = said.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(done) = done {
                self.end_drag(done & (COPY | LINK));
            }
            return;
        }
        match g.dropped {
            Some(at) if now >= at + PATIENCE => self.end_drag(0),
            Some(_) => {}
            None if now >= g.told + if g.moved { OFTEN } else { RESTS } => {
                self.go_on_dragging(now);
                self.scroll_at_edge(now);
            }
            None => {}
        }
    }

    /// Files that the user drags out of another program are at this point of the window.
    pub fn files_over(&mut self, paths: &[PathBuf], at: (f32, f32), mods: Mods, now: Instant) {
        self.pointer = at;
        self.end_dropped();
        if !self.dragging.is_going() {
            let Some(page) = self.shown().map(|s| s.page.id) else { return };
            let (mut files, mut folders) = (Vec::new(), Vec::new());
            for path in paths.iter().take(MAX_DROPPED) {
                if path.is_dir() {
                    folders.push(path.clone());
                } else if path.is_file() {
                    files.push(PickedFile::new(path.clone()));
                }
            }
            if files.is_empty() && folders.is_empty() {
                return;
            }
            // That of a folder is empty.
            let kinds = files.iter().map(|f| f.kind().to_owned()).chain(folders.iter().map(|_| String::new())).collect();
            self.dragging.going = Some(Box::new(Going {
                page,
                drag: Drag { allowed: COPY | LINK | MOVE, kinds, ..Drag::default() },
                files,
                folders,
                search: None,
                label: String::new(),
                own: false,
                mods,
                effect: 0,
                over: false,
                told: now,
                moved: true,
                dropped: None,
                outside: None,
            }));
            return self.go_on_dragging(now);
        }
        if let Some(g) = self.dragging.going.as_mut().filter(|g| !g.own) {
            g.mods = mods;
            self.move_drag(now);
        }
    }

    /// They are not over the window any more.
    pub fn files_left(&mut self) {
        if self.dragging.going.as_ref().is_some_and(|g| !g.own && g.dropped.is_none() && g.search.is_none()) {
            self.end_drag(0);
        }
    }

    /// The user has dropped them.
    pub fn files_dropped(&mut self, paths: &[PathBuf], at: (f32, f32), mods: Mods, now: Instant) {
        if self.takes_extensions(paths, at, now) {
            return;
        }
        self.files_over(paths, at, mods, now);
        if self.dragging.going.as_ref().is_some_and(|g| !g.own) {
            self.drop_drag(now);
        }
    }

    /// What the user sees under the pointer.
    pub(super) fn drag_picture(&self) -> Option<Above> {
        let g = self.dragging.going.as_ref().filter(|g| g.own && g.dropped.is_none() && g.outside.is_none())?;
        let label = if g.label.is_empty() { "\u{2026}" } else { &g.label };
        let short: String = if label.chars().count() > 40 { label.chars().take(39).chain(['\u{2026}']).collect() } else { label.to_owned() };
        let (pixels, size) = self.toolbar.panel(&[short], self.scale);
        let px = |v: f32| (v * self.scale).round() as i32;
        Some(Above::new((px(self.pointer.0 + 12.0), px(self.pointer.1 + 12.0)), pixels, size.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_scrolls_at_the_ends_only() {
        assert_eq!((stride(0.0, 500.0), stride(500.0, 0.0)), (-STRIDE, STRIDE));
        assert_eq!((stride(200.0, 200.0), stride(EDGE, 500.0)), (0.0, 0.0));
        assert!(stride(500.0, 10.0) > stride(500.0, 30.0) && stride(500.0, 30.0) > 0.0);
    }
}
