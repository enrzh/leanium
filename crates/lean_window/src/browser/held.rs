//! The pointer that the page in front holds, see [`PermissionAsk::Pointer`](lean_shell::security::PermissionAsk::Pointer),
//! and what a page hands to another program with the menu of the system.
//!
//! A page gets either only in front, right after a click or a key in it, and while nothing of
//! the browser is in use. Escape gives the pointer back, and so does whatever ends fullscreen:
//! another tab, another page, another window. The page is told, not asked.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use lean_shell::security::POINTER_HELD;
use lean_shell::session::{Command, MouseKind};

use super::{Browser, ACTIVATION};
use crate::page::PageId;

/// Longest title that is handed on, in letters.
const MAX_TITLE: usize = 512;

/// Something of a page for another program. Whoever has the window shows the menu.
pub struct Share {
    /// Its title; may be empty.
    pub title: String,
    /// An address of the web, or nothing.
    pub url: String,
    /// A text; may be empty.
    pub text: String,
    /// Where the pointer is, in the units of the window.
    pub at: (f32, f32),
    /// Whether the user has chosen a program, once that is known. The browser looks at it
    /// when it is woken.
    pub done: Arc<Mutex<Option<bool>>>,
}

#[derive(Default)]
pub(super) struct State {
    /// The page that holds the pointer, and the number of its question.
    pointer: Option<(PageId, u32)>,
    /// What is to be shown.
    share: Option<Share>,
    /// Who waits for that.
    sharing: Option<(PageId, u32, Arc<Mutex<Option<bool>>>)>,
}

impl Browser {
    /// Whether the user has just done something in this page, which he looks at, with nothing
    /// of the browser in between.
    pub(super) fn is_at(&self, index: usize, from_loading: bool, now: Instant) -> Option<PageId> {
        let page = self.focused_page(index, from_loading)?;
        let shown = self.tabs.get(index)?.shown.as_ref()?;
        let touched = shown.touched.is_some_and(|at| at >= self.in_front_since && now.saturating_duration_since(at) < ACTIVATION);
        touched.then_some(page)
    }

    pub(super) fn focused_page(&self, index: usize, from_loading: bool) -> Option<PageId> {
        let free = index == self.active && !from_loading && self.in_front && !self.in_field() && !self.has_menu() && self.asked().is_none();
        let tab = self.tabs.get(index).filter(|t| free && t.loading.is_none())?;
        Some(tab.shown.as_ref()?.page.id)
    }

    /// A page wants to hold the pointer, or not any more.
    pub(super) fn heed_pointer(&mut self, index: usize, from_loading: bool, number: u32, on: bool, now: Instant) {
        if !on {
            let page = self.tabs.get(index).and_then(|t| t.shown.as_ref()).filter(|_| !from_loading).map(|s| s.page.id);
            self.held.pointer.take_if(|held| Some(held.0) == page && held.1 == number);
            return;
        }
        let Some(page) = self.is_at(index, from_loading, now).filter(|_| self.in_page()) else {
            return self.answer_wish(index, from_loading, number, None);
        };
        let old = self.held.pointer.replace((page, number));
        self.answer_wish(index, false, number, Some(POINTER_HELD.into()));
        match old.filter(|old| old.0 == page) {
            // Another element of the same page had it.
            Some((_, old)) => self.answer_wish(index, false, old, None),
            None => self.tell("Press Esc to get the pointer back".into()),
        }
        self.dirty = true;
    }

    /// Whether the pointer stays in place and out of sight now.
    pub fn holds_pointer(&self) -> bool {
        let Some((page, _)) = self.held.pointer else { return false };
        let is_shown = self.shown().is_some_and(|s| s.page.id == page);
        is_shown && self.in_front && !self.is_covered() && !self.has_menu() && self.asked().is_none()
    }

    /// The pointer is that of the user again. The page needs another click to get it back.
    pub(super) fn release_pointer(&mut self) {
        let Some((page, number)) = self.held.pointer.take() else { return };
        let of = |t: &super::Tab| t.shown.as_ref().is_some_and(|s| s.page.id == page);
        let Some(index) = self.tabs.iter().position(of) else { return };
        self.answer_wish(index, false, number, None);
        if let Some(s) = self.tabs.get_mut(index).and_then(|t| t.shown.as_mut()) {
            s.touched = None;
        }
    }

    /// The mouse was moved so far while a page holds the pointer.
    pub fn pointer_pushed(&mut self, by: (f64, f64)) {
        if !self.holds_pointer() || !(by.0.is_finite() && by.1.is_finite()) {
            return;
        }
        let mods = self.pressed.map(|p| p.1).unwrap_or_default();
        if let Some(s) = self.shown_mut() {
            s.page.send(Command::Mouse { kind: MouseKind::Push, point: (by.0 as f32, by.1 as f32), mods });
        }
    }

    /// A page wants to hand something on: the title, the address and the text in lines.
    pub(super) fn heed_share(&mut self, index: usize, from_loading: bool, number: u32, words: &str, now: Instant) {
        let mut lines = words.splitn(3, '\n');
        let mut line = || lines.next().unwrap_or("");
        let (title, url, text) = (line(), line(), line());
        let is_web = url.is_empty() || lean_style::Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "http" | "https"));
        let page = self.is_at(index, from_loading, now).filter(|_| self.options.shares && is_web && self.held.sharing.is_none());
        let Some(page) = page.filter(|_| !(title.is_empty() && url.is_empty() && text.is_empty())) else {
            return self.answer_wish(index, from_loading, number, None);
        };
        // The menu is seen over the window only.
        self.leave_fullscreen();
        if let Some(s) = self.shown_mut() {
            s.touched = None;
        }
        let done = Arc::new(Mutex::new(None));
        let title = title.chars().filter(|c| !c.is_control()).take(MAX_TITLE).collect();
        self.held.sharing = Some((page, number, done.clone()));
        self.held.share = Some(Share { title, url: url.into(), text: text.into(), at: self.pointer, done });
        self.dirty = true;
    }

    /// Something for the menu with the programs that take it, on this window.
    pub fn take_share(&mut self) -> Option<Share> {
        self.held.share.take()
    }

    /// Tells the page what has come of it.
    pub(super) fn tend_share(&mut self) {
        let Some((page, number, done)) = &self.held.sharing else { return };
        let Some(chosen) = *done.lock().unwrap_or_else(PoisonError::into_inner) else { return };
        let (page, number) = (*page, *number);
        self.held.sharing = None;
        let of = |t: &super::Tab| t.shown.as_ref().is_some_and(|s| s.page.id == page);
        if let Some(index) = self.tabs.iter().position(of) {
            self.answer_wish(index, false, number, Some(if chosen { "+" } else { "-" }.into()));
        }
    }
}
