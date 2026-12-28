//! A dead page leaves only a history entry and a browser-drawn reload button.

use std::time::Instant;

use lean_paint::{CornerRadii, DisplayList, Rect};

use super::{Above, Browser, Entry, Tab, Toolbar};
use crate::lifecycle::Rest;
use crate::page::{PageId, PageMemory};
use crate::recover::Wake;

/// What a tab says that does not load by itself after a crash.
const ENDED: &str = "This page ended Leanium. Click to load it again.";
const ASKS: &str = "Click to load this page again.";
/// The same for one that cannot come back, see [`Tab::save`].
const ENDED_LOST: &str = "This page ended Leanium. It cannot be opened again.";
const LOST: &str = "This page cannot be opened again after a crash.";

impl Tab {
    pub(super) fn crashed(&self) -> bool {
        self.stopped && self.waits()
    }

    /// What is written in a tab that [waits](Tab::waits).
    pub(super) fn note(&self) -> &'static str {
        match (self.wake == Wake::Guilty, self.url().is_empty()) {
            (true, false) => ENDED,
            (false, false) => ASKS,
            (true, true) => ENDED_LOST,
            (false, true) => LOST,
        }
    }
}

/// In window CSS pixels, shared by drawing, hit testing and the screen reader.
pub(super) struct Notice {
    pub area: Rect,
    pub button: Rect,
    pub title: &'static str,
    pub label: &'static str,
}

impl Notice {
    pub(super) fn hit(&self, (x, y): (f32, f32)) -> bool {
        let b = self.button;
        x >= b.x && x < b.right() && y >= b.y && y < b.bottom()
    }

    pub(super) fn draw(&self, toolbar: &Toolbar, scale: f32, focused: bool) -> Above {
        let c = toolbar.colors;
        let mut list = DisplayList::new();
        let a = self.area;
        let b = self.button;
        let button = Rect::new(b.x - a.x, b.y - a.y, b.width, b.height);
        let heading = Rect::new(0.0, 0.0, a.width, (button.y - 8.0).max(0.0));
        toolbar.centered(&mut list, self.title, 18.0, heading, c.ink);
        if focused {
            for (gap, color) in [(4.0, c.ink), (2.0, c.blank)] {
                let ring = Rect::new(
                    button.x - gap,
                    button.y - gap,
                    b.width + gap * 2.0,
                    b.height + gap * 2.0,
                );
                list.fill_rounded_rect(ring, CornerRadii::uniform(8.0 + gap), color);
            }
        }
        list.fill_rounded_rect(button, CornerRadii::uniform(8.0), c.accent);
        toolbar.centered(&mut list, self.label, 14.0, button, c.on_accent);
        let (pixels, size) = toolbar.picture(&list, a.width, a.height, scale);
        Above::new(
            ((a.x * scale).round() as i32, (a.y * scale).round() as i32),
            pixels,
            size.0,
        )
    }
}

impl Browser {
    pub(super) fn focus_reload(&mut self) {
        self.close_menu();
        self.focused = false;
        self.end_find();
        self.sync_address();
    }

    pub(super) fn crash_notice(&self) -> Option<Notice> {
        self.tab().filter(|t| t.crashed())?;
        let page = self.page_area();
        let (w, h) = (page.w as f32 / self.scale, page.h as f32 / self.scale);
        let area = Rect::new(
            (w - 320.0).max(0.0) / 2.0,
            page.y as f32 / self.scale + (h - 104.0).max(0.0) / 2.0,
            w.min(320.0),
            h.min(104.0),
        );
        let width = (area.width - 8.0).clamp(0.0, 128.0);
        let button = Rect::new(
            (w - width) / 2.0,
            area.y + (area.height - 44.0).max(0.0),
            width,
            36.0,
        );
        let (title, label) = if self.store().german {
            ("Diese Seite ist abgestürzt", "Neu laden")
        } else {
            ("This page crashed", "Reload")
        };
        Some(Notice {
            area,
            button,
            title,
            label,
        })
    }

    pub(super) fn on_lost(&mut self, index: usize, page: PageId, now: Instant) {
        let Some(t) = self.tabs.get(index) else {
            return;
        };
        if t.leaving.as_ref().is_some_and(|l| l.is_about(page)) {
            self.on_leave(index, true, now);
        }
        // Leaving may have closed a tab or started another navigation.
        let Some(index) = self.tabs.iter().position(|t| t.pages().contains(&page)) else {
            return;
        };
        let active = index == self.active;
        if active {
            self.leave_fullscreen();
            self.end_pinch();
            self.end_pulls(false);
            self.tiles.clear();
            self.pressed = None;
            self.bars.clear();
        }
        let Some(t) = self.tabs.get_mut(index) else {
            return;
        };
        t.save_scroll();
        let rest = if let Some(l) = t.loading.take_if(|l| l.page.id == page) {
            // Commit the destination even without a first layout. Do not execute
            // pending refreshes or permission requests from the dead page.
            let (url, title) = match l.info {
                Some(info) => (info.url, info.title),
                None => (l.url.clone(), l.url),
            };
            t.record_entry(
                l.kind,
                Entry {
                    url: url.clone(),
                    title: title.clone(),
                    scroll: l.target,
                    document: page,
                    state: 0,
                    initiator: l.initiator,
                    posted: l.posted,
                    drafts: Default::default(),
                },
            );
            t.shown = None;
            Rest {
                url,
                title,
                forms: Vec::new(),
            }
        } else {
            let Some(s) = t.shown.take() else { return };
            Rest {
                url: s.info.url.clone(),
                title: s.info.title.clone(),
                forms: Vec::new(),
            }
        };
        t.rest = Some(rest);
        t.picture = None;
        t.frozen = false;
        t.held = None;
        t.set_memory(PageMemory::default());
        t.stopped = true;
        t.wake = Wake::Asked;
        if t.loading.is_none() {
            t.later = None;
            if active {
                self.loading_at = None;
            }
        }
        self.sync_address();
        (self.dirty, self.toolbar_dirty) = (true, true);
        self.refresh_tiles();
    }
}
