//! Notifications of extensions, as cards at the lower right end of the page. The system shows them
//! too while the window is not in front, but it does not say what becomes of them there; a click on
//! a card or on one of its buttons reaches the extension. Which of them there are, the host knows.

use std::time::{Duration, Instant};

use lean_paint::Rect;

use super::asks::has_settled;
use super::{Above, Browser};
use crate::ext::host::{Notice, Said};
use crate::ui::{self, CardPart, CardView, CARD};

/// One goes by itself after this, unless the extension wants an answer.
const LASTS: Duration = Duration::from_secs(20);
/// Most that are seen at once; the others wait below them.
const SEEN: usize = 3;
const GAP: f32 = 12.0;

struct Card {
    notice: Notice,
    click: Option<Box<dyn FnOnce() + Send>>,
    /// No other one in the window has had it.
    number: u64,
    lines: Vec<String>,
    since: Instant,
    until: Option<Instant>,
}

#[derive(Default)]
pub(super) struct State {
    /// The newest comes last.
    all: Vec<Card>,
    last: u64,
}

impl State {
    pub(super) fn is_empty(&self) -> bool {
        self.all.is_empty()
    }

    pub(super) fn wake_at(&self) -> Option<Instant> {
        self.all.iter().filter_map(|c| c.until).min()
    }
}

/// What is read out of one: its number, what it is called, where it is, and its parts.
pub(super) struct CardRead {
    pub number: u64,
    pub name: String,
    pub area: Rect,
    pub parts: Vec<(String, Rect)>,
}

fn moved(r: Rect, by: Rect) -> Rect {
    Rect::new(r.x + by.x, r.y + by.y, r.width, r.height)
}

impl Browser {
    /// An extension has something to say. What it has said by the same name before goes.
    pub(super) fn show_card(&mut self, notice: Notice, now: Instant) {
        self.add_card(notice, now, None);
    }

    pub(super) fn add_card(&mut self, notice: Notice, now: Instant, click: Option<Box<dyn FnOnce() + Send>>) {
        if !self.in_front {
            self.show_notice(&notice.name, &notice.title, &notice.body, now);
        }
        let is_same = |c: &Card| c.notice.extension == notice.extension && c.notice.id == notice.id;
        self.cards.all.retain(|c| !is_same(c));
        self.cards.last += 1;
        let (lines, until) = (self.toolbar.card_lines(&notice.body), (!notice.stays).then(|| now + LASTS));
        self.cards.all.push(Card { notice, click, number: self.cards.last, lines, since: now, until });
        self.dirty = true;
    }

    /// Takes away those that the extension has taken back, and those whose time is over.
    pub(super) fn tend_cards(&mut self, now: Instant) {
        if self.cards.is_empty() {
            return;
        }
        let house = self.house.clone();
        let mut host = house.extend.host().borrow_mut();
        let before = self.cards.all.len();
        self.cards.all.retain(|c| {
            if c.click.is_some() {
                return c.until.is_none_or(|at| at > now);
            }
            if c.until.is_some_and(|at| at <= now) {
                host.notice_said(&c.notice.extension, &c.notice.id, Said::Gone, now);
            }
            host.has_notice(&c.notice.extension, &c.notice.id)
        });
        self.dirty |= self.cards.all.len() != before;
    }

    /// The window goes, and all in it.
    pub(super) fn end_cards(&mut self, now: Instant) {
        for c in std::mem::take(&mut self.cards.all) {
            if c.click.is_none() {
                self.house.extend.host().borrow_mut().notice_said(&c.notice.extension, &c.notice.id, Said::Gone, now);
            }
        }
    }

    /// Those that are seen, the newest first, and where. Never over a question that has to be
    /// answered, over the bars, or on a page that fills the screen.
    fn notice_places(&self) -> Vec<(usize, Rect)> {
        let mut all = Vec::new();
        if self.cards.is_empty() || self.fullscreen().is_some() || self.asked().is_some() || self.is_covered() {
            return all;
        }
        let area = self.page_area();
        let left = ((area.x + area.w) as f32 / self.scale - CARD - GAP).max(0.0);
        let mut bottom = self.size.1 as f32 / self.scale - GAP;
        for (i, c) in self.cards.all.iter().enumerate().rev().take(SEEN) {
            let height = ui::card_height(c.lines.len(), c.notice.buttons.len());
            if bottom - height < self.top() {
                break;
            }
            all.push((i, Rect::new(left, bottom - height, CARD, height)));
            bottom -= height + GAP;
        }
        all
    }

    fn card_at(&self, (x, y): (f32, f32)) -> Option<(usize, CardPart)> {
        let (i, r) = self.notice_places().into_iter().find(|(_, r)| x >= r.x && y >= r.y && x < r.right() && y < r.y + r.height)?;
        let c = self.cards.all.get(i)?;
        Some((i, ui::card_part(c.lines.len(), c.notice.buttons.len(), x - r.x, y - r.y)))
    }

    /// Whether the pointer is over one. The page does not hear of it there.
    pub(super) fn is_over_card(&self) -> bool {
        !self.cards.is_empty() && self.card_at(self.pointer).is_some()
    }

    /// The primary button went down. Returns whether that was for a card. One that has just come
    /// up was not what the user wanted to click.
    pub(super) fn press_card(&mut self, now: Instant) -> bool {
        let Some((i, part)) = self.card_at(self.pointer) else { return false };
        if let Some(number) = self.cards.all.get(i).filter(|c| has_settled(c.since, now)).map(|c| c.number) {
            self.act_on_card(number, part, now);
        }
        true
    }

    pub(super) fn act_on_card(&mut self, number: u64, part: CardPart, now: Instant) {
        let Some(at) = self.cards.all.iter().position(|c| c.number == number) else { return };
        let c = self.cards.all.remove(at);
        let said = match part {
            CardPart::Body => Said::Clicked,
            CardPart::Button(i) => Said::Button(i),
            CardPart::Close => Said::Closed,
        };
        if let Some(click) = c.click {
            if said == Said::Clicked {
                click();
            }
        } else {
            self.house.extend.host().borrow_mut().notice_said(&c.notice.extension, &c.notice.id, said, now);
        }
        self.dirty = true;
        (self.waker)();
    }

    /// To be drawn above the page.
    pub(super) fn card_pictures(&self) -> Vec<Above> {
        let px = |v: f32| (v * self.scale).round() as i32;
        let of = |(i, r): (usize, Rect)| {
            let c = self.cards.all.get(i)?;
            let view = CardView { source: &c.notice.name, title: &c.notice.title, lines: &c.lines, buttons: &c.notice.buttons };
            let (pixels, size) = self.toolbar.card(&view, self.scale);
            Some(Above::new((px(r.x), px(r.y)), pixels, size.0))
        };
        self.notice_places().into_iter().filter_map(of).collect()
    }

    /// All that can be done with them, for a menu: the keyboard gets to them there.
    pub(super) fn card_deeds(&self) -> Vec<(String, u64, CardPart)> {
        let of = |c: &Card| {
            let title = if c.notice.title.is_empty() { c.notice.name.clone() } else { c.notice.title.clone() };
            let buttons = c.notice.buttons.iter().enumerate().map(|(i, b)| (format!("{b}: {title}"), c.number, CardPart::Button(i)));
            let open = std::iter::once((format!("Open: {title}"), c.number, CardPart::Body));
            open.chain(buttons).chain([(format!("Close: {title}"), c.number, CardPart::Close)]).collect::<Vec<_>>()
        };
        self.cards.all.iter().rev().flat_map(of).collect()
    }

    /// For those who have the window read to them.
    pub(super) fn cards_read(&self) -> Vec<CardRead> {
        let of = |(i, r): (usize, Rect)| {
            let c = self.cards.all.get(i)?;
            let (lines, buttons) = (c.lines.len(), c.notice.buttons.len());
            let place = |part| moved(ui::card_rect(part, lines, buttons), r);
            let title = if c.notice.title.is_empty() { &c.notice.name } else { &c.notice.title };
            let mut parts = vec![(format!("Open {title}"), place(CardPart::Body))];
            parts.extend(c.notice.buttons.iter().enumerate().map(|(i, b)| (b.clone(), place(CardPart::Button(i)))));
            parts.push(("Close notification".into(), place(CardPart::Close)));
            Some(CardRead { number: c.number, name: format!("{}: {}. {}", c.notice.name, c.notice.title, c.notice.body), area: r, parts })
        };
        self.notice_places().into_iter().filter_map(of).collect()
    }

    /// The notifications of extensions in this window, the newest last, for scripts.
    pub fn notices(&self) -> Vec<String> {
        self.cards.all.iter().map(|c| format!("{}: {}: {}", c.notice.name, c.notice.title, c.notice.body)).collect()
    }

    /// Where a part of the newest one is, for scripts: they click it as the user does. A button
    /// is meant by its label, the cross by `×`, and all else by an empty text.
    pub fn notice_place(&self, label: &str) -> Option<(f32, f32)> {
        let (i, r) = self.notice_places().into_iter().next()?;
        let c = self.cards.all.get(i)?;
        let part = match label {
            "" => CardPart::Body,
            "\u{d7}" => CardPart::Close,
            _ => CardPart::Button(c.notice.buttons.iter().position(|b| b == label)?),
        };
        let p = moved(ui::card_rect(part, c.lines.len(), c.notice.buttons.len()), r);
        Some((p.x + p.width / 2.0, p.y + p.height / 2.0))
    }
}
