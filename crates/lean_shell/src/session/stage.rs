//! What the page plays, as the browser is told for the keys of the keyboard that are for that
//! ([`Update::Playing`]), the film in a small window ([`Update::Film`]), and what the user wants of both
//! ([`Command::Stage`](super::Command::Stage)). Only of the document of the tab, not of frames.

use std::time::Instant;

use lean_dom::NodeId;
use lean_ipc::act::cut;
use lean_ipc::stage::{Do, Playing, MAX_NAME, NEXT, PREVIOUS};
use lean_js::{MediaControl, PermissionAsk};

use super::{Engine, PageSession, Update};
use crate::frames::TOP;
use crate::security::WantsPermission;

/// Seconds that the position may be off before the browser hears of it.
const OFF: f32 = 1.5;

#[derive(Default)]
pub(super) struct Stage {
    /// What the browser knows, since when, and which element that is.
    told: Option<(Playing, Instant, NodeId)>,
    /// The number of the wish for the small window, and the film.
    small: Option<(u32, NodeId)>,
    /// It has not had a picture yet.
    empty: bool,
}

impl Stage {
    /// A film is in the small window.
    pub fn is_small(&self) -> bool {
        self.small.is_some()
    }
}

/// Whether the browser would show or do something else after `new` than it does.
fn is_news(old: &Playing, since: f32, new: &Playing) -> bool {
    let at = if old.plays { old.at + since } else { old.at };
    (at - new.at).abs() > OFF || Playing { at: old.at, ..new.clone() } != *old
}

impl PageSession<'_> {
    /// Tells the browser what has changed.
    pub(super) fn follow_stage(&mut self) {
        let Engine::Live(live) = &mut self.engine else { return };
        let media = live.media();
        if !media.expects() && self.stage.told.is_none() && self.stage.small.is_none() {
            return;
        }
        if let Some(film) = media.take_small() {
            self.updates.push(Update::Film(Box::new(film)));
            self.stage.empty = false;
        }
        // Its element is gone, or has another film: the window goes, too.
        let gone = self.stage.small.take_if(|s| !media.has(s.1));
        if let Some((number, _)) = gone {
            media.show_small(None);
            let origin = self.services.borrow().page.security.origin().to_string();
            self.updates.push(Update::Permission(Box::new(WantsPermission { number, origin, ask: PermissionAsk::Small(None) })));
            self.stir(|js| js.permission_answered(number, None));
            return self.follow_stage();
        }
        // One that rests has no next picture: it makes that of its place anew.
        if let Some((_, film)) = self.stage.small.filter(|_| std::mem::take(&mut self.stage.empty)) {
            if let Some((_, state)) = media.on_stage(None).filter(|s| s.0 == film && !s.1.playing) {
                self.stir(|js| js.media_control(film, MediaControl::Seek(state.at)));
                return;
            }
        }
        let last = self.stage.told.as_ref().map(|t| t.2);
        let found = media.on_stage(last);
        let services = self.services.borrow();
        let Some((node, state)) = found.filter(|_| services.frames.seat.me == TOP) else {
            if self.stage.told.take().is_some() {
                self.updates.push(Update::Playing(None));
            }
            return;
        };
        let video = if media.has_picture(node) { lean_ipc::stage::VIDEO } else { 0 };
        let menu = if state.volume > 0.0 { 0 } else { lean_ipc::stage::MENU_ONLY };
        let info = services.session.as_deref();
        let name = |of: fn(&lean_js::MediaSessionInfo) -> &str| cut(info.map_or("", of), MAX_NAME).to_owned();
        let can = |action: &str| info.is_some_and(|i| i.actions.iter().any(|a| a == action));
        let seconds = |v: f64| if v.is_finite() { v.max(0.0) as f32 } else { 0.0 };
        let new = Playing {
            title: name(|i| &i.title),
            artist: name(|i| &i.artist),
            album: name(|i| &i.album),
            plays: state.playing,
            at: seconds(state.at),
            long: seconds(state.duration),
            actions: video
                | menu
                | if can("nexttrack") { NEXT } else { 0 }
                | if can("previoustrack") { PREVIOUS } else { 0 },
        };
        drop(services);
        let same = self.stage.told.as_ref().is_some_and(|(old, at, of)| *of == node && !is_news(old, at.elapsed().as_secs_f32(), &new));
        if !same {
            self.stage.told = Some((new.clone(), Instant::now(), node));
            self.updates.push(Update::Playing(Some(Box::new(new))));
        }
    }

    /// Looks whether a wish is for the small window: from now on its pictures are made.
    pub(super) fn note_small(&mut self, wish: &WantsPermission) {
        let film = match wish.ask {
            PermissionAsk::Small(film) => film,
            PermissionAsk::MenuPicture(node, _) => Some(node),
            _ => return,
        };
        self.stage.small = film.map(|film| (wish.number, film));
        self.stage.empty = film.is_some();
        if let Engine::Live(live) = &mut self.engine {
            live.media().show_small(film);
        }
    }

    /// The browser has answered a wish: that for the small window is over.
    pub(super) fn end_small(&mut self, number: u32) {
        if self.stage.small.take_if(|s| s.0 == number).is_some() {
            if let Engine::Live(live) = &mut self.engine {
                live.media().show_small(None);
            }
        }
    }

    /// Does what the user wants of what plays: what the page has for that, or else with the
    /// element.
    pub(super) fn work_stage(&mut self, what: Do) {
        // The keys are still for a page that has stopped behind other tabs: it goes on, or what it
        // plays would stand still. It stops again later, unless it is heard.
        if self.frozen && what != Do::Shown {
            self.hidden_since = Instant::now();
            self.set_activity(self.hidden_activity());
        }
        let plays = self.stage.told.as_ref().is_some_and(|t| t.0.plays);
        let what = match what {
            Do::Toggle if plays => Do::Pause,
            Do::Toggle => Do::Play,
            other => other,
        };
        let (action, time) = match what {
            Do::Play | Do::Toggle => ("play", None),
            Do::Pause => ("pause", None),
            Do::Next => ("nexttrack", None),
            Do::Previous => ("previoustrack", None),
            Do::Seek(at) => ("seekto", Some(f64::from(at.max(0.0)))),
            Do::Picture(ticket) => {
                let Some((_, _, node)) = self.stage.told.as_ref().filter(|t| t.0.actions & lean_ipc::stage::VIDEO != 0) else { return };
                let node = *node;
                self.stir(|js| js.media_control(node, MediaControl::Picture(ticket)));
                return;
            }
            Do::Shown => {
                if let Engine::Live(live) = &mut self.engine {
                    live.media().small_is_free();
                }
                return;
            }
        };
        if self.stir(|js| js.media_session_action(action, time, None)) == Some(true) {
            return;
        }
        let Some(node) = self.stage.told.as_ref().map(|t| t.2) else { return };
        let control = match what {
            Do::Play => MediaControl::Play,
            Do::Pause => MediaControl::Pause,
            Do::Seek(to) => MediaControl::Seek(f64::from(to.max(0.0))),
            _ => return,
        };
        self.stir(|js| js.media_control(node, control));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_menu_request_spares_page_activation() {
        assert!(PermissionAsk::MenuPicture(NodeId::DOCUMENT, 1).is_free());
        assert!(!PermissionAsk::Small(Some(NodeId::DOCUMENT)).is_free());
    }

    #[test]
    fn time_that_goes_by_is_no_news() {
        let old = Playing { plays: true, at: 10.0, long: 60.0, ..Playing::default() };
        let at = |at: f32| Playing { at, ..old.clone() };
        assert!(!is_news(&old, 5.0, &at(15.2)) && is_news(&old, 5.0, &at(30.0)) && is_news(&old, 5.0, &at(10.0)));
        assert!(is_news(&old, 0.0, &Playing { plays: false, ..old.clone() }));
        assert!(is_news(&old, 0.0, &Playing { title: "a".into(), ..old.clone() }));
        assert!(is_news(&old, 0.0, &Playing { actions: lean_ipc::stage::VIDEO, ..old.clone() }));
        let rests = Playing { plays: false, ..old };
        assert!(!is_news(&rests, 100.0, &rests));
    }
}
