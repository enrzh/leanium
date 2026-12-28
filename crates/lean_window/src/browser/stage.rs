//! What the pages play, outside of the window: with the keys of the keyboard that are for that,
//! and a film in a small window above all others.
//!
//! There is one of each for all windows of the program. The keys belong to the page that has
//! begun to play last, and the system never hears of what a private window plays. The small
//! window belongs to the page that has asked for it just after the user has done something in
//! it, and goes with that page. Which page that is and how large a picture may be is decided
//! here and in `lean_ipc::stage`, whatever a page process says.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use lean_ipc::stage::{Do, Film, Playing, NEXT, PREVIOUS};
use lean_shell::session::Command;
use lean_sys::StageKey;

use super::{Browser, ACTIVATION};
use crate::page::PageId;

/// More than these do not wait for one window.
const WAITING: usize = 64;

/// What the system does. All of it is called by the thread of the window, and must not wait.
pub trait StageTools: Send + Sync {
    /// Shows what plays, or nothing any more.
    fn playing(&self, playing: Option<&Playing>);
    /// Shows a picture in the small window with the site that it is from, always and where the film
    /// does not get to, or closes the window. False if it cannot be had.
    fn film(&self, film: Option<(&Film, &str)>) -> bool;
    /// Whether the film in it plays now.
    fn plays(&self, plays: bool);
    /// What the user has pressed since the last call.
    fn pressed(&self) -> Vec<StageKey>;
}

/// See the top of the file. The copies of one are the same.
#[derive(Clone)]
pub struct Stage {
    tools: Arc<dyn StageTools>,
    list: Arc<Mutex<List>>,
}

impl std::fmt::Debug for Stage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Stage")
    }
}

/// Whose film is in the small window.
#[derive(Clone, Debug, PartialEq)]
struct Small {
    page: PageId,
    /// That of its wish.
    number: u32,
    /// As the browser knows it, and not as the page says.
    site: String,
    /// It has had a picture, so the window is there.
    open: bool,
}

#[derive(Default)]
struct List {
    /// The one that has begun last is the last.
    pages: Vec<(PageId, Playing)>,
    // Never considered by owner() or published to the system.
    private: Vec<(PageId, Playing)>,
    pictures: Vec<(PageId, u32, Instant)>,
    ticket: u32,
    small: Option<Small>,
    /// For pages, maybe of other windows.
    waiting: Vec<(PageId, Command)>,
}

impl List {
    fn sessions(&self, private: bool) -> &[(PageId, Playing)] {
        if private {
            &self.private
        } else {
            &self.pages
        }
    }

    /// Whose the keys are.
    fn owner(&self) -> Option<&(PageId, Playing)> {
        let mut eligible = self
            .pages
            .iter()
            .rev()
            .filter(|p| p.1.actions & lean_ipc::stage::MENU_ONLY == 0);
        eligible
            .clone()
            .find(|p| p.1.plays)
            .or_else(|| eligible.next())
    }

    fn redeem(&mut self, page: PageId, ticket: u32, now: Instant) -> bool {
        let Some(i) = self
            .pictures
            .iter()
            .position(|p| (p.0, p.1) == (page, ticket))
        else {
            return false;
        };
        now.saturating_duration_since(self.pictures.swap_remove(i).2) < ACTIVATION
    }

    fn put(&mut self, page: PageId, playing: Option<Playing>) {
        let at = self.pages.iter().position(|p| p.0 == page);
        match (playing, at) {
            (Some(new), Some(at)) if !new.plays || self.pages[at].1.plays => self.pages[at].1 = new,
            (new, at) => {
                if let Some(at) = at {
                    self.pages.remove(at);
                }
                self.pages.extend(new.map(|new| (page, new)));
            }
        }
    }

    fn send(&mut self, page: PageId, command: Command) {
        if self.waiting.len() < WAITING {
            self.waiting.push((page, command));
        }
    }
}

impl Stage {
    /// One with these tools.
    pub fn new(tools: Arc<dyn StageTools>) -> Stage {
        Stage { tools, list: Arc::default() }
    }

    /// That of the system.
    pub fn of_system() -> Option<Stage> {
        cfg!(target_os = "macos").then(|| Stage::new(Arc::new(System)))
    }

    fn list(&self) -> MutexGuard<'_, List> {
        self.list.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What a page plays.
    fn put(&self, page: PageId, playing: Option<Playing>) {
        let mut list = self.list();
        let old = list.owner().cloned();
        list.put(page, playing);
        let new = list.owner();
        if new != old.as_ref() {
            self.tools.playing(new.map(|n| &n.1));
        }
    }

    /// Closes the small window. The page hears of it, unless it has said so itself.
    fn close(&self, list: &mut List, tell: bool) {
        if let Some(Small { page, number, .. }) = list.small.take() {
            self.tools.film(None);
            if tell {
                list.send(page, Command::Permission { number, answer: None });
            }
        }
    }

    /// A page is gone.
    fn forget(&self, page: PageId) {
        self.put(page, None);
        let mut list = self.list();
        if list.small.as_ref().is_some_and(|s| s.page == page) {
            self.close(&mut list, false);
        }
        list.waiting.retain(|w| w.0 != page);
        list.private.retain(|p| p.0 != page);
        list.pictures.retain(|p| p.0 != page);
    }

    /// Hands what the user has pressed to the pages that it is for.
    fn press(&self, list: &mut List) {
        for key in self.tools.pressed() {
            let small = list.small.as_ref().map(|s| s.page);
            let owner = list.owner().map(|(page, playing)| (*page, playing.plays, playing.actions));
            let mut to_owner = |what: Do, may: bool| {
                if let Some((page, ..)) = owner.filter(|_| may) {
                    list.send(page, Command::Stage(what));
                }
            };
            let can = |bit: u8| owner.is_some_and(|o| o.2 & bit != 0);
            match key {
                StageKey::Play => to_owner(Do::Play, true),
                StageKey::Pause => to_owner(Do::Pause, true),
                StageKey::Toggle => to_owner(if owner.is_some_and(|o| o.1) { Do::Pause } else { Do::Play }, true),
                StageKey::Next => to_owner(Do::Next, can(NEXT)),
                StageKey::Previous => to_owner(Do::Previous, can(PREVIOUS)),
                StageKey::Seek(at) => to_owner(Do::Seek(at.max(0.0) as f32), true),
                // The page knows whether its film plays, also in a private window.
                StageKey::SmallToggle => {
                    if let Some(page) = small {
                        list.send(page, Command::Stage(Do::Toggle));
                    }
                }
                StageKey::SmallClose => {
                    if let Some(page) = small {
                        list.send(page, Command::Stage(Do::Pause));
                    }
                    self.close(list, true);
                }
            }
        }
    }
}

struct System;

impl StageTools for System {
    fn playing(&self, playing: Option<&Playing>) {
        lean_sys::show_playing(playing.map(|p| lean_sys::NowPlaying {
            title: &p.title,
            artist: &p.artist,
            album: &p.album,
            plays: p.plays,
            at: p.at.into(),
            long: p.long.into(),
            next: p.actions & NEXT != 0,
            previous: p.actions & PREVIOUS != 0,
        }));
    }

    fn film(&self, film: Option<(&Film, &str)>) -> bool {
        let Some((film, site)) = film else {
            lean_sys::close_small();
            return true;
        };
        lean_sys::show_small(film.width, film.height, &film.pixels, site)
    }

    fn plays(&self, plays: bool) {
        lean_sys::small_plays(plays);
    }

    fn pressed(&self) -> Vec<StageKey> {
        lean_sys::take_stage_keys()
    }
}

/// A page that is on a stage. It leaves that when this is dropped, and goes along with its tab to
/// another window.
pub(super) struct OnStage {
    stage: Stage,
    page: PageId,
    /// It has said last that it plays.
    plays: bool,
}

impl Drop for OnStage {
    fn drop(&mut self) {
        self.stage.forget(self.page);
    }
}

/// The pages of this window that are on a stage, until they or the window are gone.
#[derive(Default)]
pub(super) struct State {
    stage: Option<Stage>,
    pages: Vec<OnStage>,
    pub(super) visible: bool,
}

impl State {
    fn show_button(&mut self, wanted: bool, question: bool) -> bool {
        !question && std::mem::replace(&mut self.visible, wanted) != wanted
    }

    fn note(&mut self, stage: &Stage, page: PageId) {
        if !self.pages.iter().any(|p| p.page == page) {
            self.put(OnStage { stage: stage.clone(), page, plays: false });
        }
    }

    fn plays(&self, page: PageId) -> bool {
        self.pages.iter().any(|p| p.page == page && p.plays)
    }

    /// A page comes with its tab.
    pub(super) fn put(&mut self, page: OnStage) {
        self.stage.get_or_insert_with(|| page.stage.clone());
        self.pages.push(page);
    }

    /// A page goes with its tab.
    pub(super) fn take(&mut self, page: PageId) -> Option<OnStage> {
        self.pages.iter().position(|p| p.page == page).map(|at| self.pages.swap_remove(at))
    }
}

impl Browser {
    fn stage_page(&self, index: usize, from_loading: bool) -> Option<PageId> {
        self.tabs.get(index).and_then(|t| t.shown.as_ref()).filter(|_| !from_loading).map(|s| s.page.id)
    }

    /// A page plays something, or nothing any more.
    pub(super) fn heed_playing(&mut self, index: usize, from_loading: bool, mut playing: Option<Playing>) {
        if from_loading {
            // It has no place yet; it is told once it has.
            if let Some(l) = self.tabs.get_mut(index).and_then(|t| t.loading.as_mut()) {
                l.live.playing = playing;
            }
            return;
        }
        let (Some(stage), Some(page)) = (self.options.stage.clone(), self.stage_page(index, false)) else { return };
        let plays = playing.as_ref().is_some_and(|p| p.plays);
        self.staged.note(&stage, page);
        if let Some(p) = self.staged.pages.iter_mut().find(|p| p.page == page) {
            p.plays = plays;
        }
        if stage.list().small.as_ref().is_some_and(|s| s.page == page) {
            stage.tools.plays(plays);
        }
        // The system shows it on the locked screen, too.
        if let Some(p) = playing.as_mut().filter(|p| p.title.is_empty()) {
            p.title = self.tabs.get(index).map(|t| t.title()).unwrap_or_default();
        }
        if self.is_private() {
            let mut list = stage.list();
            list.private.retain(|p| p.0 != page);
            list.private.extend(playing.map(|p| (page, p)));
        } else {
            stage.put(page, playing);
        }
    }

    /// A page of `origin` wants its film in the small window, or not any more. An answer says that it
    /// is over.
    pub(super) fn heed_small(&mut self, index: usize, from_loading: bool, number: u32, origin: &str, on: bool, ticket: Option<u32>, now: Instant) {
        let (stage, page) = (self.options.stage.clone(), self.stage_page(index, from_loading));
        if !on {
            if let (Some(stage), Some(page)) = (stage, page) {
                let mut list = stage.list();
                // Its own only.
                if list.small.as_ref().is_some_and(|s| (s.page, s.number) == (page, number)) {
                    stage.close(&mut list, false);
                }
            }
            return;
        }
        let (front, since) = (index == self.active && self.in_front, self.in_front_since);
        let shown = self.tabs.get_mut(index).and_then(|t| t.shown.as_mut()).filter(|_| !from_loading && front && ticket.is_none());
        let touched = shown.and_then(|s| s.touched.take()).filter(|at| *at >= since && now.saturating_duration_since(*at) < ACTIVATION);
        let (Some(stage), Some(page)) = (stage, page) else { return self.answer_wish(index, from_loading, number, None) };
        {
            let mut list = stage.list();
            // The one that is there makes room, and hears of it. If it is of the same page, that has
            // given it up already, whatever comes of the new wish.
            let menu = ticket.is_some_and(|id| list.redeem(page, id, now));
            if menu || touched.is_some() || list.small.as_ref().is_some_and(|s| s.page == page) {
                stage.close(&mut list, true);
            }
            if !menu && touched.is_none() {
                return self.answer_wish(index, from_loading, number, None);
            }
            let site = origin.split_once("://").map_or(origin, |o| o.1).to_owned();
            list.small = Some(Small { page, number, site, open: false });
        }
        self.staged.note(&stage, page);
    }

    /// The next picture for it.
    pub(super) fn heed_film(&mut self, index: usize, from_loading: bool, film: &Film) {
        let (Some(stage), Some(page)) = (self.options.stage.clone(), self.stage_page(index, from_loading)) else { return };
        let mut list = stage.list();
        let Some(site) = list.small.as_ref().filter(|s| film.is_sound() && s.page == page).map(|s| s.site.clone()) else { return };
        if stage.tools.film(Some((film, &site))) {
            // The window does not know yet whether it plays, and the page says so only when that changes.
            if list.small.as_mut().is_some_and(|s| !std::mem::replace(&mut s.open, true)) {
                stage.tools.plays(self.staged.plays(page));
            }
            list.send(page, Command::Stage(Do::Shown));
        } else {
            stage.close(&mut list, true);
        }
    }

    /// Lets go of pages that are gone, and hands the others what is for them.
    pub(super) fn tend_stage(&mut self) {
        let Some(stage) = self.options.stage.clone() else { return };
        let question = self.bar_question().is_some();
        // A window with no sessions of its own can still control other windows.
        if self.staged.pages.is_empty() {
            let visible = !stage.list().sessions(self.is_private()).is_empty();
            self.toolbar_dirty |= self.staged.show_button(visible, question);
            return;
        }
        let pages: Vec<PageId> = self.tabs.iter().filter_map(|t| t.shown.as_ref()).map(|s| s.page.id).collect();
        self.staged.pages.retain(|p| pages.contains(&p.page));
        let mut list = stage.list();
        let visible = !list.sessions(self.is_private()).is_empty();
        self.toolbar_dirty |= self.staged.show_button(visible, question);
        stage.press(&mut list);
        for (page, command) in list.waiting.extract_if(.., |w| pages.contains(&w.0)) {
            if let Some(s) = self.tabs.iter().filter_map(|t| t.shown.as_ref()).find(|s| s.page.id == page) {
                s.page.send(command);
            }
        }
    }

    pub(super) fn media_sessions(&self, start: usize, count: usize) -> Vec<(PageId, Playing, bool)> {
        let Some(stage) = &self.options.stage else { return Vec::new() };
        let list = stage.list();
        list.sessions(self.is_private()).iter().rev().skip(start).take(count).map(|(page, p)| {
            (*page, p.clone(), list.small.as_ref().is_some_and(|s| s.page == *page))
        }).collect()
    }

    pub(super) fn media_choice(&self, page: PageId, mut action: Do, now: Instant) {
        let Some(stage) = &self.options.stage else { return };
        let mut list = stage.list();
        if !list.sessions(self.is_private()).iter().any(|p| p.0 == page) || list.waiting.len() >= WAITING {
            return;
        }
        if matches!(action, Do::Picture(_)) {
            if list.small.as_ref().is_some_and(|s| s.page == page) {
                stage.close(&mut list, true);
                return;
            }
            list.pictures
                .retain(|p| now.saturating_duration_since(p.2) < ACTIVATION);
            if list.pictures.len() >= WAITING {
                return;
            }
            let ticket = list.ticket.wrapping_add(1).max(1);
            list.ticket = ticket;
            list.pictures.push((page, ticket, now));
            action = Do::Picture(ticket);
        }
        list.send(page, Command::Stage(action));
    }

    /// Something waits for a page of this window.
    pub(super) fn stage_at(&self) -> Option<Instant> {
        let list = self.staged.stage.as_ref()?.list();
        list.waiting.iter().any(|w| self.staged.pages.iter().any(|p| p.page == w.0)).then(Instant::now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Tools {
        said: Mutex<Vec<String>>,
        keys: Mutex<Vec<StageKey>>,
    }

    impl Tools {
        fn say(&self, what: String) {
            self.said.lock().unwrap().push(what);
        }

        fn said(&self) -> Vec<String> {
            std::mem::take(&mut self.said.lock().unwrap())
        }
    }

    impl StageTools for Tools {
        fn playing(&self, playing: Option<&Playing>) {
            self.say(playing.map_or("nothing".into(), |p| format!("{} {}", p.title, p.plays)));
        }

        fn film(&self, film: Option<(&Film, &str)>) -> bool {
            self.say(format!("{film:?}"));
            true
        }

        fn plays(&self, _: bool) {}

        fn pressed(&self) -> Vec<StageKey> {
            std::mem::take(&mut self.keys.lock().unwrap())
        }
    }

    fn small(page: PageId, number: u32) -> Option<Small> {
        Some(Small { page, number, site: "a.test".into(), open: false })
    }

    fn song(title: &str, plays: bool) -> Option<Playing> {
        Some(Playing { title: title.into(), plays, ..Playing::default() })
    }

    #[test]
    fn menu_actions_address_the_older_session_without_switching_the_keys() {
        let stage = Stage::new(Arc::new(Tools::default()));
        let options = crate::Options { stage: Some(stage.clone()), ..crate::Options::default() };
        let mut browser = Browser::new(options, (600, 400), 1.0, Arc::new(|| ()));
        stage.put(1, Some(Playing { title: "old".into(), plays: true, actions: lean_ipc::stage::VIDEO, ..Playing::default() }));
        stage.put(2, song("new", true));
        let now = Instant::now();
        for label in ["Pause · old", "Picture in Picture · old"] {
            browser.open_media(0);
            assert!(browser.choose_menu(label, now));
        }
        let list = stage.list();
        assert_eq!(list.owner().map(|p| p.0), Some(2));
        assert!(matches!(
            list.waiting.as_slice(),
            [
                (1, Command::Stage(Do::Pause)),
                (1, Command::Stage(Do::Picture(1)))
            ]
        ));
        assert_eq!(list.pictures, [(1, 1, now)]);
    }

    #[test]
    fn media_button_waits_for_the_answer() {
        let mut state = State::default();
        assert!(!state.show_button(true, true) && !state.visible);
        assert!(state.show_button(true, false));
        assert!(!state.show_button(false, true) && state.visible);
    }

    #[test]
    fn picture_tickets_are_per_operation() {
        let now = Instant::now();
        let stage = Stage::new(Arc::new(Tools::default()));
        let window = || {
            let options = crate::Options {
                stage: Some(stage.clone()),
                ..crate::Options::default()
            };
            Browser::new(options, (600, 400), 1.0, Arc::new(|| ()))
        };
        let (first, second) = (window(), window());
        for page in [1, 2] {
            stage.put(
                page,
                Some(Playing {
                    actions: lean_ipc::stage::VIDEO,
                    ..Playing::default()
                }),
            );
        }
        first.media_choice(1, Do::Picture(0), now);
        second.media_choice(2, Do::Picture(0), now);
        first.media_choice(1, Do::Picture(0), now);
        let mut list = stage.list();
        assert!(!list.redeem(1, 2, now));
        assert!(list.redeem(2, 2, now) && list.redeem(1, 1, now));
        assert!(!list.redeem(1, 1, now) && !list.redeem(1, 3, now + ACTIVATION));
    }

    #[test]
    fn silent_video_is_only_in_the_menu() {
        let mut list = List::default();
        list.put(1, song("music", true));
        list.put(
            2,
            Some(Playing {
                plays: true,
                actions: lean_ipc::stage::MENU_ONLY,
                ..Default::default()
            }),
        );
        assert_eq!(list.sessions(false).len(), 2);
        assert_eq!(list.owner().unwrap().0, 1);
        list.put(1, None);
        assert!(list.owner().is_none());
    }

    #[test]
    fn the_keys_belong_to_the_last_that_began() {
        let tools = Arc::new(Tools::default());
        let stage = Stage::new(tools.clone());
        stage.put(1, song("a", true));
        stage.put(2, song("b", true));
        assert_eq!(tools.said(), ["a true", "b true"]);
        // News of the other one is none for the system.
        stage.put(1, song("c", true));
        assert_eq!(tools.said(), [""; 0]);
        let press = |key: StageKey| {
            tools.keys.lock().unwrap().push(key);
            let mut list = stage.list();
            stage.press(&mut list);
            list.waiting.drain(..).map(|w| (w.0, format!("{:?}", w.1))).collect::<Vec<_>>()
        };
        assert_eq!(press(StageKey::Toggle), [(2, "Stage(Pause)".to_owned())]);
        // The page has nothing after it.
        assert!(press(StageKey::Next).is_empty());
        // While it rests, the one that plays has them.
        stage.put(2, song("b", false));
        assert_eq!(tools.said(), ["c true"]);
        stage.forget(1);
        assert_eq!(tools.said(), ["b false"]);
        assert_eq!(press(StageKey::Toggle), [(2, "Stage(Play)".to_owned())]);
        stage.forget(2);
        assert_eq!(tools.said(), ["nothing"]);
        assert!(press(StageKey::Play).is_empty());
    }

    /// A page says once what it plays, also before it can be seen.
    #[test]
    fn what_a_page_plays_before_it_is_shown() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = format!("http://{}/", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                std::thread::spawn(move || {
                    let mut head = [0u8; 4096];
                    let n = stream.read(&mut head).unwrap_or(0);
                    let slow = head[..n].starts_with(b"GET /slow.css ");
                    if slow {
                        std::thread::sleep(std::time::Duration::from_millis(1000));
                    }
                    let (kind, body) = if slow { ("css", "") } else { ("html", "<link rel=stylesheet href=/slow.css><p>x") };
                    let _ = write!(stream, "HTTP/1.1 200 OK\r\ncontent-type: text/{kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
                });
            }
        });
        let tools = Arc::new(Tools::default());
        let options = crate::Options { stage: Some(Stage::new(tools.clone())), ..crate::Options::default() };
        let mut b = Browser::new(options, (300, 200), 1.0, Arc::new(|| ()));
        b.navigate(&at, Instant::now());
        let start = Instant::now();
        let mut wait = |b: &mut Browser, done: &dyn Fn(&Browser) -> bool| {
            while !done(b) {
                assert!(start.elapsed().as_secs() < 20);
                std::thread::sleep(std::time::Duration::from_millis(5));
                b.update(Instant::now());
            }
        };
        wait(&mut b, &|b| b.tabs[0].loading.is_some());
        b.heed_playing(0, true, song("early", true));
        assert!(tools.said().is_empty());
        wait(&mut b, &|b| b.tabs[0].loading.is_none() && b.url() == at);
        assert_eq!(tools.said(), ["early true"]);
    }

    #[test]
    fn a_page_stays_on_the_stage_when_its_tab_moves() {
        let tools = Arc::new(Tools::default());
        let stage = Stage::new(tools.clone());
        let (mut one, mut other) = (State::default(), State::default());
        one.note(&stage, 1);
        stage.put(1, song("a", true));
        stage.list().small = small(1, 5);
        assert_eq!(tools.said(), ["a true"]);
        let page = one.take(1).unwrap();
        drop(one);
        other.put(page);
        assert!(tools.said().is_empty() && stage.list().small.is_some() && other.stage.is_some());
        // There is no window for it after all.
        drop(other.take(1));
        assert_eq!(tools.said(), ["nothing", "None"]);
    }

    #[test]
    fn the_small_window_goes_with_its_page() {
        let tools = Arc::new(Tools::default());
        let stage = Stage::new(tools.clone());
        stage.list().small = small(1, 5);
        tools.keys.lock().unwrap().push(StageKey::SmallClose);
        {
            let mut list = stage.list();
            stage.press(&mut list);
            let sent: Vec<_> = list.waiting.drain(..).map(|w| w.1).collect();
            assert!(matches!(sent[..], [Command::Stage(Do::Pause), Command::Permission { number: 5, answer: None }]));
        }
        assert_eq!(tools.said(), ["None"]);
        stage.list().small = small(2, 6);
        stage.forget(1);
        assert!(stage.list().small.is_some());
        stage.forget(2);
        assert!(stage.list().small.is_none());
        assert_eq!(tools.said(), ["None"]);
    }
}
