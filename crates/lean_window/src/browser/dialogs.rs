//! `alert`, `confirm` and `prompt` in the window.
//!
//! A dialog belongs to its tab and is shown over the page of it. It does not
//! bring the tab to the front, and the tab strip, the toolbar and the shortcuts
//! stay as they are, so no page can keep the user. The script of the page waits
//! meanwhile on the thread of the page.

use std::collections::HashMap;

use lean_paint::{Color, CornerRadii, DisplayList, Rect};
use lean_shell::dialogs::{Answer, DialogKind, Question};

use super::{type_into, Above, Browser, Tab};
use crate::input::{Key, Mods};
use crate::page::{PageHandle, PageId};
use crate::ui::{self, Toolbar, TEXT};
use crate::urlbar::LineEdit;

/// Widest dialog.
const WIDTH: f32 = 440.0;
/// Space around what is in it.
const PAD: f32 = 16.0;
/// Most lines of a message that are shown.
const LINES: usize = 10;
/// Height of a line.
const LINE: f32 = 18.0;
/// Most bytes in the field of a prompt.
const FIELD_BYTES: usize = 8000;

/// A question of a page that is not answered yet.
pub(super) struct Asked {
    question: Question,
    /// The message as it is broken into lines.
    lines: Vec<String>,
    pub(super) edit: LineEdit,
    /// No more dialogs of this page, says the user.
    stop: bool,
}

impl Asked {
    pub(super) fn takes_text(&self) -> bool {
        self.question.kind == DialogKind::Prompt
    }

    fn insert(&mut self, text: &str) {
        if self.takes_text() && self.edit.text().len().saturating_add(text.len()) <= FIELD_BYTES {
            self.edit.insert(text);
        }
    }
}

/// Where the parts of a dialog are, in CSS px of the window.
struct Parts {
    all: Rect,
    ok: Rect,
    cancel: Option<Rect>,
    field: Option<Rect>,
    stop: Option<Rect>,
}

fn parts(a: &Asked, window: f32, top: f32) -> Parts {
    let width = (window - 16.0).clamp(200.0, WIDTH);
    let (x, y) = (((window - width) / 2.0).max(0.0).round(), top + 12.0);
    let (left, inner) = (x + PAD, width - 2.0 * PAD);
    let mut at = y + PAD + 28.0 + a.lines.len() as f32 * LINE + 8.0;
    let mut row = |shown: bool, height: f32| {
        shown.then(|| {
            let r = Rect::new(left, at, inner, height);
            at += height + 8.0;
            r
        })
    };
    let field = row(a.takes_text(), 30.0);
    let stop = row(a.question.again, 22.0);
    let button = |from_right: f32| Rect::new(x + width - PAD - from_right, at + 4.0, 88.0, 30.0);
    let cancel = (a.question.kind != DialogKind::Alert).then(|| button(184.0));
    let all = Rect::new(x, y, width, at + 4.0 + 30.0 + PAD - y);
    Parts { all, ok: button(88.0), cancel, field, stop }
}

/// Breaks a message into the lines that are shown.
fn wrap(toolbar: &Toolbar, text: &str, room: f32) -> Vec<String> {
    let mut widths = HashMap::new();
    let mut width = |c: char| *widths.entry(c).or_insert_with(|| toolbar.width_of(c.encode_utf8(&mut [0; 4])));
    let mut out: Vec<String> = Vec::new();
    for paragraph in text.split('\n') {
        if out.len() > LINES {
            break;
        }
        let (mut line, mut wide) = (String::new(), 0.0);
        for c in paragraph.chars() {
            let c = if c.is_control() { ' ' } else { c };
            let w = width(c);
            if wide + w > room && !line.is_empty() {
                // At the last space, if there is one.
                let rest = line.rfind(' ').map(|i| line.split_off(i + 1)).unwrap_or_default();
                wide = rest.chars().map(&mut width).sum();
                out.push(std::mem::replace(&mut line, rest));
                if out.len() > LINES {
                    break;
                }
            }
            line.push(c);
            wide += w;
        }
        out.push(line);
    }
    if out.len() > LINES {
        out.truncate(LINES);
        if let Some(last) = out.last_mut() {
            last.push('…');
        }
    }
    out
}

impl Tab {
    /// Whether a script of this tab waits for the user; a tab behind is
    /// marked for that.
    pub(super) fn waits_for_answer(&self) -> bool {
        self.asking().is_some()
    }

    /// The dialog to show, and the page that waits for the answer.
    fn asking(&self) -> Option<(&Asked, &PageHandle)> {
        let shown = self.shown.as_ref().and_then(|s| Some((s.live.dialog.as_deref()?, &s.page)));
        shown.or_else(|| self.loading.as_ref().and_then(|l| Some((l.live.dialog.as_deref()?, &l.page))))
    }

    fn asking_mut(&mut self) -> Option<&mut Asked> {
        let shown = self.shown.as_mut().and_then(|s| s.live.dialog.as_deref_mut());
        shown.or_else(|| self.loading.as_mut().and_then(|l| l.live.dialog.as_deref_mut()))
    }
}

/// A dialog for someone who does not see it. Places are in CSS px of the window.
pub(super) struct Said<'a> {
    pub origin: &'a str,
    pub message: &'a str,
    pub all: Rect,
    pub ok: Rect,
    pub cancel: Option<Rect>,
    /// With what is in it.
    pub field: Option<(Rect, &'a str)>,
    /// With whether it is on.
    pub stop: Option<(Rect, bool)>,
}

impl Browser {
    /// What is asked in the tab in front.
    pub(super) fn dialog_parts(&self) -> Option<Said<'_>> {
        let a = self.asked()?;
        let p = parts(a, self.size.0 as f32 / self.scale, self.top());
        Some(Said {
            origin: &a.question.origin,
            message: &a.question.message,
            all: p.all,
            ok: p.ok,
            cancel: p.cancel,
            field: p.field.map(|r| (r, a.edit.text())),
            stop: p.stop.map(|r| (r, a.stop)),
        })
    }

    /// Who asks what in the tab in front, if a script waits there.
    pub fn dialog(&self) -> Option<(&str, &str)> {
        self.asked().map(|a| (a.question.origin.as_str(), a.question.message.as_str()))
    }

    /// Answers that: OK or cancel, and whether the page may ask again. A prompt
    /// gets what is in its field. Returns false if nothing is asked.
    pub fn answer_dialog(&mut self, accept: bool, stop: bool) -> bool {
        self.answer_tab(self.active, accept, stop)
    }

    pub(super) fn asked(&self) -> Option<&Asked> {
        self.tabs.get(self.active).and_then(Tab::asking).map(|a| a.0)
    }

    pub(super) fn asked_mut(&mut self) -> Option<&mut Asked> {
        self.tabs.get_mut(self.active).and_then(Tab::asking_mut)
    }

    fn answer_tab(&mut self, index: usize, accept: bool, stop: bool) -> bool {
        let Some(t) = self.tabs.get_mut(index) else { return false };
        let Some((asked, page)) = t.asking() else { return false };
        let answer = Answer { accept, text: asked.edit.text().to_owned(), stop: stop || asked.stop };
        page.answer(asked.question.number, answer);
        match &mut t.shown {
            Some(s) if s.live.dialog.is_some() => s.live.dialog = None,
            _ => {
                if let Some(l) = &mut t.loading {
                    l.live.dialog = None;
                }
            }
        }
        self.dirty = true;
        self.toolbar_dirty = true;
        true
    }

    /// Cancels what the page on screen asks, as the tab goes elsewhere.
    pub(super) fn dismiss_dialog(&mut self, index: usize) {
        if self.tabs.get(index).is_some_and(|t| t.shown.as_ref().is_some_and(|s| s.live.dialog.is_some())) {
            self.answer_tab(index, false, false);
        }
    }

    pub(super) fn on_dialog(&mut self, index: usize, page: PageId, question: Question) {
        let room = (self.size.0 as f32 / self.scale - 16.0).clamp(200.0, WIDTH) - 2.0 * PAD;
        let lines = wrap(&self.toolbar, &question.message, room);
        let mut edit = LineEdit::default();
        edit.set(&question.default);
        edit.select_all();
        let asked = Box::new(Asked { question, lines, edit, stop: false });
        let Some(t) = self.tabs.get_mut(index) else { return };
        let live = match (&mut t.loading, &mut t.shown) {
            (Some(l), _) if l.page.id == page => &mut l.live,
            (_, Some(s)) if s.page.id == page => {
                if s.live.popup.take().is_some() {
                    s.page.send(lean_shell::session::Command::Choose(None));
                }
                &mut s.live
            }
            _ => return,
        };
        live.dialog = Some(asked);
        self.toolbar_dirty = true;
        // A tab behind shows it when the user comes to it, and is marked until
        // then.
        if index == self.active {
            // The page does not hide who asks.
            self.leave_fullscreen();
            self.pressed = None;
            self.preedit.clear();
            self.dirty = true;
        }
    }

    /// Text of an input method.
    pub(super) fn dialog_text(&mut self, text: &str) {
        if let Some(a) = self.asked_mut() {
            a.insert(text);
            self.dirty = true;
        }
    }

    pub(super) fn dialog_key(&mut self, key: &Key, mods: Mods, again: bool) {
        match key {
            // A key that is held down does not answer one dialog after another.
            Key::Enter if !again => {
                self.answer_dialog(true, false);
            }
            Key::Escape if !again => {
                self.answer_dialog(false, false);
            }
            Key::Enter | Key::Escape | Key::Tab => {}
            _ => {
                if let Some(a) = self.asked_mut().filter(|a| a.takes_text()) {
                    type_into(&mut a.edit, key, mods);
                    if a.edit.text().len() > FIELD_BYTES {
                        a.edit.set("");
                    }
                    self.dirty = true;
                }
            }
        }
    }

    /// Another text for the field of a prompt.
    pub(super) fn enter_in_dialog(&mut self, text: &str) {
        if let Some(a) = self.asked_mut().filter(|a| a.takes_text() && text.len() <= FIELD_BYTES) {
            a.edit.select_all();
            a.edit.insert(text);
            self.dirty = true;
        }
    }

    /// The primary button went down in the page while something is asked.
    pub(super) fn click_dialog(&mut self) {
        let window = self.size.0 as f32 / self.scale;
        let (x, y) = self.pointer;
        let hit = |r: Rect| x >= r.x && x < r.right() && y >= r.y && y < r.bottom();
        let Some(p) = self.asked().map(|a| parts(a, window, self.top())) else { return };
        if hit(p.ok) {
            self.answer_dialog(true, false);
        } else if p.cancel.is_some_and(hit) {
            self.answer_dialog(false, false);
        } else if p.stop.is_some_and(hit) {
            if let Some(a) = self.asked_mut() {
                a.stop = !a.stop;
                self.dirty = true;
            }
        }
    }

    pub(super) fn dialog_picture(&self) -> Option<Above> {
        let a = self.asked()?;
        let p = parts(a, self.size.0 as f32 / self.scale, self.top());
        let t = &self.toolbar;
        let c = t.colors;
        let at = |r: Rect| Rect::new(r.x - p.all.x, r.y - p.all.y, r.width, r.height);
        let (w, h) = (p.all.width, p.all.height);
        let mut l = DisplayList::new();
        let round = |l: &mut DisplayList, r: Rect, radius: f32, color: Color| l.fill_rounded_rect(r, CornerRadii::uniform(radius), color);
        round(&mut l, Rect::new(0.0, 0.0, w, h), 10.0, c.edge);
        round(&mut l, Rect::new(1.0, 1.0, w - 2.0, h - 2.0), 9.0, c.surface);
        // The end of a long name says whose it is.
        let says = " says";
        let who = t.end_of(&a.question.origin, w - 2.0 * PAD - t.width_of(says));
        t.text(&mut l, &format!("{who}{says}"), TEXT, PAD, PAD + 8.0, c.faint);
        l.push_clip_rect(Rect::new(PAD, PAD + 20.0, w - 2.0 * PAD, h - PAD - 20.0));
        for (i, line) in a.lines.iter().enumerate() {
            t.text(&mut l, line, TEXT, PAD, PAD + 28.0 + (i as f32 + 0.5) * LINE, c.ink);
        }
        l.pop_clip();
        if let Some(r) = p.field.map(at) {
            round(&mut l, r, 6.0, c.accent);
            round(&mut l, Rect::new(r.x + 1.5, r.y + 1.5, r.width - 3.0, r.height - 3.0), 5.0, c.surface);
            let text = a.edit.text();
            let room = r.width - 16.0;
            let to = |end: usize| t.width_of(text.get(..end).unwrap_or(text));
            // The caret stays in sight.
            let caret = to(a.edit.caret());
            let x = r.x + 8.0 - (caret - room).max(0.0);
            l.push_clip_rect(Rect::new(r.x + 6.0, r.y, room + 4.0, r.height));
            let selected = a.edit.selection();
            if !selected.is_empty() {
                let (from, end) = (to(selected.start), to(selected.end));
                l.fill_rect(Rect::new(x + from, r.y + 6.0, end - from, 18.0), c.selected);
            }
            t.text(&mut l, text, TEXT, x, r.y + r.height / 2.0, c.ink);
            l.fill_rect(Rect::new(x + caret, r.y + 7.0, 1.0, 16.0), c.ink);
            l.pop_clip();
        }
        if let Some(r) = p.stop.map(at) {
            let square = Rect::new(r.x, r.y + 4.0, 14.0, 14.0);
            round(&mut l, square, 3.0, if a.stop { c.accent } else { c.edge });
            if a.stop {
                t.centered(&mut l, "✓", 12.0, square, c.on_accent);
            } else {
                round(&mut l, Rect::new(square.x + 1.0, square.y + 1.0, 12.0, 12.0), 2.0, c.surface);
            }
            t.text(&mut l, "Stop this page from opening dialogs", TEXT, r.x + 22.0, r.y + 11.0, c.ink);
        }
        if let Some(r) = p.cancel.map(at) {
            round(&mut l, r, 15.0, c.field);
            t.centered(&mut l, "Cancel", TEXT, r, c.ink);
        }
        round(&mut l, at(p.ok), 15.0, c.accent);
        t.centered(&mut l, "OK", TEXT, at(p.ok), c.on_accent);
        let (pixels, size) = t.picture(&l, w, h, self.scale);
        let px = |v: f32| (v * self.scale).round() as i32;
        Some(Above::new((px(p.all.x), px(p.all.y)), pixels, size.0))
    }
}
