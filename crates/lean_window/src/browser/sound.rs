//! The sign of sound on a tab, and silencing it. What is heard is known by what is played, see
//! `lean_sys::sound`; the page is not asked, and does not learn that the user has silenced it.

use std::time::Instant;

use lean_sys::sound;

use super::{Browser, Tab};
use crate::page::PageId;
use crate::ui::{self, Sound, Zone};

#[derive(Default)]
pub(super) struct State {
    /// The pages that this window silences.
    muted: Vec<PageId>,
    /// When a tab that is heard may not be any more.
    until: Option<Instant>,
}

impl State {
    pub(super) fn wake_at(&self) -> Option<Instant> {
        self.until
    }
}

impl Drop for State {
    fn drop(&mut self) {
        self.muted.iter().for_each(|page| sound::mute(*page, false));
    }
}

/// Until when a tab is heard, if it is.
fn heard(tab: &Tab, now: Instant) -> Option<Instant> {
    tab.pages().into_iter().filter(|p| *p != 0).filter_map(sound::heard_until).filter(|at| *at > now).max()
}

impl Browser {
    /// Silences the pages of the tabs that the user has silenced, also those that have just come,
    /// and looks which tabs are heard.
    pub(super) fn tend_sounds(&mut self, now: Instant) {
        let mut muted = Vec::new();
        {
            let store = self.shared.store.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            for t in &mut self.tabs {
                // Both documents can have a player until the navigation commits.
                let shown = t.shown.as_ref().is_some_and(|s| s.live.local_mute || store.quiet.shown(&s.info.url, &s.live.sound_host));
                if let Some(s) = t.shown.as_ref().filter(|_| shown) {
                    muted.push(s.page.id);
                }
                if let Some(l) = t.loading.as_ref().filter(|l| store.quiet.has(l.info.as_ref().map_or(l.url.as_str(), |info| info.url.as_str()))) {
                    muted.push(l.page.id);
                }
                t.muted = if t.shown.is_some() { shown } else { store.quiet.has(t.url()) };
            }
        }
        if muted != self.sounds.muted {
            // First the new ones: another window may just have given a tab to this one.
            muted.iter().filter(|p| !self.sounds.muted.contains(p)).for_each(|p| sound::mute(*p, true));
            self.sounds.muted.iter().filter(|p| !muted.contains(p)).for_each(|p| sound::mute(*p, false));
            self.sounds.muted = muted;
        }
        self.sounds.until = None;
        for t in &mut self.tabs {
            let until = heard(t, now);
            // That one hides all others.
            let sound = if let Some(sign) = super::capture::sign(t) {
                sign
            } else if t.muted {
                Sound::Muted
            } else if until.is_some() {
                Sound::On
            } else {
                Sound::None
            };
            self.toolbar_dirty |= std::mem::replace(&mut t.sound, sound) != sound;
            if until.is_some() && !t.muted {
                self.sounds.until = [self.sounds.until, until].into_iter().flatten().min();
            }
        }
    }

    pub(super) fn press_sound(&mut self, index: usize, now: Instant) {
        if self.tabs.get(index).is_some_and(|t| super::capture::is_capture(t.sound)) {
            self.end_capture(index, now);
        } else {
            self.mute_tab(index, now);
        }
    }

    /// Silences the site visible in this tab, or lets it be heard again.
    pub(super) fn mute_tab(&mut self, index: usize, now: Instant) {
        if let Some(t) = self.tabs.get(index) {
            let url = t.shown.as_ref().map_or_else(|| t.url(), |s| s.info.url.as_str());
            if crate::quiet::host(url).is_some() {
                self.store().quiet.toggle(url, self.shared.client.profile());
            } else if let Some(s) = self.tabs.get_mut(index).and_then(|t| t.shown.as_mut()) {
                // A local file or opaque URL has no host to remember.
                s.live.local_mute = !s.live.local_mute;
            }
            self.tend_sounds(now);
        }
    }

    /// The sign is there only if there is something to tell.
    pub(super) fn on_sound(&self, zone: Zone, x: f32) -> Zone {
        let Zone::Tab(i) = zone else { return zone };
        if self.tabs.get(i).is_none_or(|t| t.sound == Sound::None) {
            return zone;
        }
        let sign = ui::place_of(Zone::Sound(self.slot(i)), self.size.0 as f32 / self.scale, self.ends, self.tab_row(), false);
        if (sign.x..sign.right()).contains(&x) { Zone::Sound(i) } else { zone }
    }

    /// Whether each tab is heard.
    pub fn sounds(&self) -> Vec<Sound> {
        self.tabs.iter().map(|t| t.sound).collect()
    }
}
