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
        let pages = |t: &Tab| t.pages().into_iter().filter(|p| *p != 0);
        let muted: Vec<PageId> = self.tabs.iter().filter(|t| t.muted).flat_map(pages).collect();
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

    /// Silences a tab, or lets it be heard again.
    pub(super) fn mute_tab(&mut self, index: usize, now: Instant) {
        if let Some(t) = self.tabs.get_mut(index) {
            t.muted = !t.muted;
            self.tend_sounds(now);
        }
    }

    /// The sign is there only if there is something to tell.
    pub(super) fn on_sound(&self, zone: Zone, x: f32) -> Zone {
        let Zone::Tab(i) = zone else { return zone };
        if self.tabs.get(i).is_none_or(|t| t.sound == Sound::None) {
            return zone;
        }
        let sign = ui::place_of(Zone::Sound(i), self.size.0 as f32 / self.scale, self.ends, self.tab_row(), false);
        if (sign.x..sign.right()).contains(&x) { Zone::Sound(i) } else { zone }
    }

    /// Whether each tab is heard.
    pub fn sounds(&self) -> Vec<Sound> {
        self.tabs.iter().map(|t| t.sound).collect()
    }
}
