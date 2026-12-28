//! The camera, the microphone and the screen: which page may turn them on, and how the user sees and ends that.
//!
//! A page asks in front, at first without a click, as pages of calls do. The answer is kept for its
//! site. Private windows keep only explicit site settings. `lean_sys::capture` turns on nothing for a page
//! that is not allowed here, and everything off once that is over: when the page goes, when the user takes his
//! answer back, or when he clicks the sign. The sign is on the tab, and on top of the page where
//! that fills the screen; it comes from the devices, not from the page.

use lean_shell::security::Permission;
use lean_sys::capture::{self, Live};
use std::time::Instant;

use super::asks::PATIENCE;
use super::permissions::Question;
use super::{Above, Browser, Tab, ACTIVATION};
use crate::page::PageId;
use crate::permissions::Kind;
use crate::ui::{self, Sound};

/// Most wishes of one page that wait for one answer.
const WISHES: usize = 100;

/// A page that may turn something on.
pub(super) struct Allowed {
    page: PageId,
    origin: String,
    /// The answer is that of the site, and goes with it.
    kept: Live,
}

#[derive(Default)]
pub(super) struct State {
    allowed: Vec<Allowed>,
    /// Those that were asked about, or turned off by the user: they need a click for the next time.
    asked: Vec<PageId>,
}

impl Drop for State {
    fn drop(&mut self) {
        self.allowed.iter().for_each(|a| capture::end(a.page));
    }
}

/// The question for these.
fn kind_of(what: Live) -> Kind {
    match (what.camera, what.microphone) {
        (true, true) => Kind::CameraAndMicrophone,
        (true, false) => Kind::Camera,
        _ => Kind::Microphone,
    }
}

/// What a question is about.
fn meant(kind: Kind) -> Live {
    let both = kind == Kind::CameraAndMicrophone;
    Live { camera: both || kind == Kind::Camera, microphone: both || kind == Kind::Microphone, screen: false }
}

/// What the tab shows, if anything is on.
pub(super) fn sign(tab: &Tab) -> Option<Sound> {
    let live = tab.pages().into_iter().filter(|p| *p != 0).map(capture::live).fold(Live::default(), |a, b| Live {
        camera: a.camera || b.camera,
        microphone: a.microphone || b.microphone,
        screen: a.screen || b.screen,
    });
    if live.screen {
        // That says the most.
        return Some(Sound::Screen);
    }
    match (live.camera, live.microphone) {
        (true, true) => Some(Sound::Both),
        (true, false) => Some(Sound::Camera),
        (false, true) => Some(Sound::Microphone),
        _ => None,
    }
}

impl Browser {
    /// What the user has said for a site.
    fn said(&self, origin: &str) -> [Permission; 2] {
        // Private windows have their own ephemeral store. Only an explicit
        // change in the site menu is kept there, never a prompt answer.
        let store = self.store();
        [Kind::Camera, Kind::Microphone].map(|kind| store.permissions.of(origin, kind))
    }

    /// A page that is there wants to see or hear the user.
    pub(super) fn heed_capture(&mut self, index: usize, number: u32, origin: String, wants: Live, now: Instant) {
        let front = index == self.active && self.in_front;
        let since = self.in_front_since;
        let Some(t) = self.tabs.get_mut(index).filter(|_| front && wants.any()) else {
            return self.answer_wish(index, false, number, None);
        };
        let Some(s) = t.shown.as_mut() else { return };
        let page = s.page.id;
        if let Some(q) = t.wish.as_mut().filter(|q| q.page == page) {
            // The same question once more, or another one, which has to wait for a click.
            if q.kind == kind_of(wants) && q.origin == origin && q.numbers.len() < WISHES {
                return q.numbers.push(number);
            }
            return self.answer_wish(index, false, number, None);
        }
        let is_fresh = !self.captures.asked.contains(&page);
        let touched = s.touched.filter(|at| *at >= since && now.saturating_duration_since(*at) < ACTIVATION).is_some();
        if !is_fresh && !touched {
            return self.answer_wish(index, false, number, None);
        }
        let [camera, microphone] = self.said(&origin);
        let is = |state| wants.camera && camera == state || wants.microphone && microphone == state;
        if is(Permission::Denied) {
            return self.answer_wish(index, false, number, None);
        }
        if !is(Permission::Ask) {
            self.let_capture(page, origin, wants, wants);
            return self.answer_wish(index, false, number, Some(String::new()));
        }
        let asks = Live { camera: wants.camera && camera == Permission::Ask, microphone: wants.microphone && microphone == Permission::Ask, screen: false };
        if is_fresh {
            self.captures.asked.push(page);
        }
        self.leave_fullscreen();
        let version = Some(self.store().permissions.watch(&origin, kind_of(asks)));
        if let Some(t) = self.tabs.get_mut(index) {
            if let Some(s) = &mut t.shown {
                s.touched = None;
            }
            t.wish = Some(Question { version, rich: false, page, numbers: vec![number], kind: kind_of(asks), origin, until: now + PATIENCE, since: None, about: None, more: None });
            self.toolbar_dirty = true;
        }
    }

    /// A page that is there wants to see the screen. The picker of the system is the question, and it comes only after
    /// a click on the page.
    pub(super) fn heed_sharing(&mut self, index: usize, number: u32, origin: String, now: Instant) {
        let (front, since) = (index == self.active && self.in_front, self.in_front_since);
        let shown = self.tabs.get_mut(index).and_then(|t| t.shown.as_mut()).filter(|_| front);
        let touched = |s: &mut super::Shown| s.touched.take().filter(|at| *at >= since && now.saturating_duration_since(*at) < ACTIVATION).is_some();
        let page = shown.and_then(|s| touched(s).then_some(s.page.id));
        if let Some(page) = page {
            self.leave_fullscreen();
            self.let_capture(page, origin, Live { screen: true, ..Live::default() }, Live::default());
        }
        self.answer_wish(index, false, number, page.map(|_| String::new()));
    }

    fn let_capture(&mut self, page: PageId, origin: String, what: Live, kept: Live) {
        capture::allow(page, what);
        match self.captures.allowed.iter_mut().find(|a| a.page == page) {
            Some(a) => {
                a.kept.camera |= kept.camera;
                a.kept.microphone |= kept.microphone;
            }
            None => self.captures.allowed.push(Allowed { page, origin, kept }),
        }
    }

    /// The user has answered.
    pub(super) fn answer_capture(&mut self, q: &Question, allowed: bool) {
        let mut what = meant(q.kind);
        if !self.is_private() {
            let mut store = self.store();
            for (kind, is_meant) in [(Kind::Camera, what.camera), (Kind::Microphone, what.microphone)] {
                if is_meant {
                    store.permissions.set(&q.origin, kind, allowed);
                }
            }
            store.permissions.keep(self.shared.client.profile());
        }
        if allowed {
            self.captures.asked.retain(|p| *p != q.page);
            let [camera, microphone] = self.said(&q.origin).map(|said| said == Permission::Granted);
            let kept = Live { camera, microphone, screen: false };
            // The rest of what the page wanted was allowed before.
            what = Live { camera: what.camera || camera, microphone: what.microphone || microphone, screen: false };
            self.let_capture(q.page, q.origin.clone(), what, kept);
        }
        q.numbers.iter().for_each(|number| self.answer_wish(self.active, false, *number, allowed.then(String::new)));
    }

    /// Turns everything off for pages that are gone, and where the user has taken his answer back.
    pub(super) fn tend_captures(&mut self) {
        if self.captures.allowed.is_empty() && self.captures.asked.is_empty() {
            return;
        }
        let there: Vec<PageId> = self.tabs.iter().flat_map(|t| t.pages()).filter(|p| *p != 0).collect();
        self.captures.asked.retain(|p| there.contains(p));
        let mut all = std::mem::take(&mut self.captures.allowed);
        all.retain(|a| {
            let [camera, microphone] = self.said(&a.origin);
            // A private prompt allows just this page. Blocking in the site
            // menu also revokes such a one-time grant.
            let allowed = |state: Permission, kept: bool| {
                state == Permission::Granted || (!kept && state == Permission::Ask)
            };
            let live = capture::allowed(a.page);
            let stays = there.contains(&a.page)
                && (!live.camera || allowed(camera, a.kept.camera))
                && (!live.microphone || allowed(microphone, a.kept.microphone));
            if !stays {
                capture::end(a.page);
            }
            stays
        });
        self.captures.allowed = all;
    }

    /// The user has clicked the sign.
    pub(super) fn end_capture(&mut self, index: usize, now: Instant) {
        let Some(t) = self.tabs.get(index) else { return };
        for page in t.pages().into_iter().filter(|p| *p != 0) {
            capture::end(page);
            self.captures.allowed.retain(|a| a.page != page);
            if !self.captures.asked.contains(&page) {
                self.captures.asked.push(page);
            }
        }
        // The click was not for the page.
        if let Some(s) = self.tabs.get_mut(index).and_then(|t| t.shown.as_mut()) {
            s.touched = None;
        }
        self.tend_sounds(now);
    }

    /// What is known here of a page that goes to another window.
    pub(super) fn take_capture(&mut self, page: PageId) -> Option<Allowed> {
        let all = &mut self.captures.allowed;
        all.iter().position(|a| a.page == page).map(|at| all.swap_remove(at))
    }

    pub(super) fn put_capture(&mut self, allowed: Allowed) {
        self.captures.allowed.push(allowed);
    }

    /// The sign where there are no tabs to be seen.
    pub(super) fn capture_picture(&self) -> Option<Above> {
        self.fullscreen()?;
        let line = match self.tab()?.sound {
            Sound::Camera => "\u{25cf} Camera on",
            Sound::Microphone => "\u{25cf} Microphone on",
            Sound::Both => "\u{25cf} Camera and microphone on",
            Sound::Screen => "\u{25cf} The screen is shared",
            _ => return None,
        };
        let (pixels, size) = self.toolbar.panel(&[line.into()], self.scale);
        let (area, gap) = (self.page_area(), (12.0 * self.scale) as i32);
        Some(Above::new(((area.x + area.w - size.0 as i32 - gap).max(0), area.y + gap), pixels, size.0))
    }
}

/// Whether this sign says that something is on, and not only that it is heard.
pub(super) fn is_capture(sound: Sound) -> bool {
    matches!(sound, ui::Sound::Camera | ui::Sound::Microphone | ui::Sound::Both | ui::Sound::Screen)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_question_is_about_what_it_says() {
        for (camera, microphone) in [(true, false), (false, true), (true, true)] {
            let what = Live { camera, microphone, screen: false };
            assert_eq!(meant(kind_of(what)), what);
        }
        assert_eq!(meant(Kind::Clipboard), Live::default());
        assert!(is_capture(Sound::Both) && !is_capture(Sound::On));
    }
}
