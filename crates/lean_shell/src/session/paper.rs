//! A tab that shows a PDF file, see [`paper_page`](crate::paper_page): its link that
//! saves the file, what it says when a page cannot be drawn, and what the user does with
//! the text and the links on the pages, see [`paper_text`](crate::paper_text).
//!
//! A link on a page is followed like any other: while the pointer is over it, a hidden
//! element of the document has its address and stands for what is under the pointer.

use super::clicked::Clicked;
use super::*;
use crate::download::Offer;
use crate::paper_page;
use crate::paper_text::{Chosen, Spot, Texts, Unit, SIGHT};
use lean_ipc::media::fields::Kind;
use lean_layout::HitResult;

impl PageSession<'_> {
    /// Whether the user has changed something in the form of the file.
    pub(super) fn paper_touched(&self) -> bool {
        !self.defaults.is_empty() && self.services.borrow().paper.as_ref().and_then(|p| p.paper.as_ref()).is_some_and(|p| !p.fields().is_empty())
    }

    /// The same, if no copy has it.
    pub(super) fn paper_unsaved(&self) -> bool {
        if !self.paper_touched() {
            return false;
        }
        let Some(values) = self.paper_values() else { return false };
        let services = self.services.borrow();
        let Some(viewer) = services.paper.as_ref() else { return false };
        let changed = viewer.paper.as_ref().is_some_and(|p| p.fields().iter().zip(&values).any(|(f, value)| f.value != *value));
        changed && viewer.saved.as_ref() != Some(&values)
    }

    /// The focus has moved in a file with a form.
    pub(super) fn move_in_form(&mut self, from: Option<NodeId>, to: Option<NodeId>) {
        let has_form = self.services.borrow().paper.as_ref().and_then(|p| p.paper.as_ref()).is_some_and(|p| !p.fields().is_empty());
        if !has_form {
            return;
        }
        if let Some(from) = from {
            self.spread_value(from);
        }
        if let Some(to) = to {
            self.reveal_field(to);
        }
    }

    /// A field can be in several places of the file, and all of them show the same.
    fn spread_value(&mut self, from: NodeId) {
        let (value, others) = self.engine.doc(|d| {
            let (kind, group) = (forms::text_kind(d, from), d.attr(from, a::NAME));
            if kind.is_none() || group.is_none() {
                return (String::new(), Vec::new());
            }
            let value = forms::value(d, from);
            let same = |n: &NodeId| *n != from && d.attr(*n, a::NAME) == group && forms::text_kind(d, *n).is_some() && forms::value(d, *n) != value;
            let others: Vec<_> = d.descendants(d.root()).filter(same).map(|n| (n, forms::text_kind(d, n) == Some(forms::TextKind::Area))).collect();
            (value, others)
        });
        for (node, is_area) in others {
            self.remember(node);
            if is_area {
                self.write_area(node, &value);
            } else {
                self.set_value(node, Some(&value));
            }
        }
    }

    /// What the file has in a field is in the picture of its page. From the first focus on the
    /// control is seen instead, with all others of the same field.
    pub(super) fn reveal_field(&mut self, node: NodeId) {
        const CLEAR: &str = "opacity:0;";
        let changes = self.engine.doc(|d| {
            let group = d.attr(node, a::NAME);
            let mut changes = Vec::new();
            for n in d.descendants(d.root()) {
                if n != node && (group.is_none() || group != d.attr(n, a::NAME)) {
                    continue;
                }
                if let Some(style) = d.attr_by_name(n, "style").filter(|s| s.contains(CLEAR)) {
                    changes.push((n, style.replace(CLEAR, "")));
                }
            }
            changes
        });
        for (n, style) in changes {
            self.set_attr(n, "style", Some(&style));
        }
    }

    /// What is in the fields of the form now, in their order. `None` if there is no form.
    fn paper_values(&self) -> Option<Vec<String>> {
        let services = self.services.borrow();
        let fields = services.paper.as_ref()?.paper.as_ref()?.fields();
        if fields.is_empty() {
            return None;
        }
        // Fields on pages that are not shown stay as they are.
        let mut values: Vec<_> = fields.iter().map(|f| f.value.clone()).collect();
        self.engine.doc(|d| {
            for n in d.descendants(d.root()) {
                let Some(i) = d.attr(n, a::ID).and_then(|id| id.strip_prefix("widget")?.parse::<usize>().ok()) else { continue };
                let (Some(f), Some(value)) = (fields.get(i).filter(|f| !f.locked), values.get_mut(i)) else { continue };
                *value = match f.kind {
                    Kind::Check | Kind::Radio => u8::from(d.attr(n, a::CHECKED).is_some()).to_string(),
                    _ => forms::value(d, n),
                };
            }
        });
        Some(values)
    }

    /// The file that the document shows, to be saved. The browser has it already, so
    /// it is not sent for again. If its form was filled in, a copy with that; `None` if that
    /// cannot be made.
    pub(super) fn paper_file(&self, touched: Option<Instant>) -> Option<Answer> {
        let values = self.paper_values();
        let services = self.services.borrow();
        let viewer = services.paper.as_ref()?;
        let (name, bytes) = match (values, &viewer.paper) {
            (Some(values), Some(paper)) if paper.fields().iter().zip(&values).any(|(f, value)| f.value != *value) => {
                let bytes = paper.filled(values)?;
                (format!("{}-filled.pdf", viewer.name.strip_suffix(".pdf").unwrap_or(&viewer.name)), bytes)
            }
            _ => (viewer.name.clone(), viewer.bytes.to_vec()),
        };
        Some(Answer::of(&name, paper_page::MIME, bytes, touched).made_in(&self.security))
    }

    /// A copy with what is in the fields now goes to the downloads.
    pub(super) fn paper_is_saved(&self) {
        let values = self.paper_values();
        if let Some(viewer) = self.services.borrow_mut().paper.as_mut() {
            viewer.saved = values;
        }
    }

    /// Says that a copy could not be made.
    pub(super) fn failed_copy(&mut self) {
        let line = self.engine.doc(|d| d.descendants(d.root()).find(|n| d.attr(*n, a::ID) == Some("copy-error")));
        if let Some(line) = line {
            self.set_attr(line, "hidden", None);
        }
    }

    /// Whether a link is the one that saves the file.
    pub(super) fn save_paper(&mut self, clicked: &Clicked) -> bool {
        if clicked.whole.as_ref().is_none_or(|u| u.as_str() != paper_page::SAVE) {
            return false;
        }
        let touched = self.services.borrow().just_touched();
        let Some(file) = self.paper_file(touched) else {
            if self.services.borrow().paper.is_none() {
                return false;
            }
            self.failed_copy();
            return true;
        };
        if !self.sandboxed("allow-downloads") {
            self.paper_is_saved();
            self.updates.push(Update::Save(Save::Take(Offer::from(file))));
        }
        true
    }

    /// Shows the line about pages that cannot be drawn.
    pub(super) fn tell_trouble(&mut self) {
        if !self.services.borrow_mut().paper.as_mut().is_some_and(|p| p.take_trouble()) {
            return;
        }
        let line = self.engine.doc(|d| d.descendants(d.root()).find(|n| d.attr(*n, a::ID) == Some(paper_page::TROUBLE)));
        if let Some(line) = line {
            self.set_attr(line, "hidden", None);
        }
    }

    // ----- what can be read on the pages -----

    /// Does something with the text of the file, if there is one.
    pub(super) fn texts<R>(&self, f: impl FnOnce(&mut Texts) -> R) -> Option<R> {
        self.services.borrow_mut().paper.as_mut()?.texts.as_mut().map(f)
    }

    /// The number of the page that an element shows.
    fn sheet_at(&self, node: NodeId) -> Option<u32> {
        self.texts(|_| ())?;
        self.know_sheets();
        self.texts(|t| t.sheets.iter().position(|n| *n == node))?.map(|i| i as u32)
    }

    /// Whether an element is a page of a file.
    pub(super) fn is_sheet(&self, node: NodeId) -> bool {
        self.sheet_at(node).is_some()
    }

    /// Looks for the elements of the pages. The document has no scripts and is whole
    /// from the start, so they stay.
    fn know_sheets(&self) {
        if self.texts(|t| t.sheets.is_empty()) == Some(true) {
            let (sheets, link) = self.engine.doc(paper_page::parts);
            self.texts(|t| (t.sheets, t.link) = (sheets, link));
        }
    }

    /// Where a page is, in page coordinates of the document.
    fn sheet_area(&self, page: u32) -> Option<Rect> {
        let node = self.texts(|t| t.sheets.get(page as usize).copied())??;
        self.rect_of(node).map(|r| r.0).filter(|r| r.width > 0.0 && r.height > 0.0)
    }

    /// What a point of the viewport is on a page, or the closest place on it.
    fn spot_on(&self, page: u32, point: (f32, f32)) -> Option<Spot> {
        let (area, scroll) = (self.sheet_area(page)?, self.scroll());
        let x = (point.0 + scroll.0 - area.x) / area.width;
        let y = (point.1 + scroll.1 - area.y) / area.height;
        Some(Spot { page, at: (x.clamp(0.0, 1.0), y.clamp(0.0, 1.0)) })
    }

    /// The first page that ends below this height of the document.
    fn sheet_from(&self, y: f32) -> u32 {
        self.know_sheets();
        let (mut from, mut to) = (0, self.texts(|t| t.sheets.len()).unwrap_or(0) as u32);
        while from < to {
            let mid = from + (to - from) / 2;
            if self.sheet_area(mid).is_some_and(|r| r.bottom() <= y) {
                from = mid + 1;
            } else {
                to = mid;
            }
        }
        from
    }

    /// The pages in sight, and where they are.
    fn sheets_in_sight(&self) -> Vec<(u32, Rect)> {
        let (top, height) = (self.scroll().1, self.height());
        let first = self.sheet_from(top);
        let areas = (first..).map_while(|page| Some((page, self.sheet_area(page)?)));
        areas.take_while(|(_, r)| r.y < top + height).take(SIGHT).collect()
    }

    /// Changes what is under the pointer if that is text or a link of a page.
    pub(super) fn look_at_paper(&mut self, hit: &mut HitResult, point: (f32, f32)) {
        let Some(spot) = self.sheet_at(hit.node).and_then(|page| self.spot_on(page, point)) else { return };
        let Some((under, Some(link))) = self.texts(|t| (t.under(spot), t.link)) else { return };
        if let Some(address) = under.link {
            let same = self.engine.doc(|d| d.attr(link, a::HREF) == Some(address.as_str()));
            // What was pressed stays the same until it is let go.
            if !same && self.input.pressed.is_some() {
                return;
            }
            if !same {
                self.set_attr(link, "href", Some(address.as_str()));
            }
            (hit.node, hit.link_href_node, hit.text_offset) = (link, Some(link), None);
        } else if under.text {
            hit.cursor = Cursor::Text;
        }
    }

    /// Where a fragment like `#page=2&down=9` leads, in page coordinates: the browser makes
    /// these for links in the file, but anybody can write one.
    pub(super) fn paper_place(&self, fragment: &str) -> Option<f32> {
        let (page, down) = fragment.strip_prefix("page=")?.split_once("&down=")?;
        let (page, down) = (page.parse::<u32>().ok()?.checked_sub(1)?, down.parse::<u16>().ok()?);
        self.texts(|_| ())?;
        self.know_sheets();
        let area = self.sheet_area(page)?;
        Some(area.y + area.height * f32::from(down) / f32::from(u16::MAX))
    }

    /// Selects all of the file. `false` if there is none.
    pub(super) fn choose_paper(&mut self) -> bool {
        let any = self.texts(Texts::choose_all) == Some(true);
        if any {
            self.update_listens();
        }
        any
    }

    /// Whether something of the pages is selected, or is being.
    pub(super) fn has_chosen(&self) -> bool {
        self.texts(|t| t.chosen.is_some()) == Some(true)
    }

    /// The pointer went down. Returns whether it begins to select something of a page;
    /// else nothing of them is selected any more. `free`: nothing there is pressed.
    pub(super) fn choose_from(&mut self, target: NodeId, point: (f32, f32), free: bool, extend: bool) -> bool {
        let to = self.sheet_at(target).filter(|_| free).and_then(|page| self.spot_on(page, point));
        let unit = match self.input.clicks {
            0 | 1 => Unit::Letter,
            2 => Unit::Word,
            _ => Unit::Line,
        };
        self.texts(|t| {
            let old = t.chosen.filter(|_| extend);
            t.chosen = to.map(|to| Chosen { from: old.map_or(to, |c| c.from), to, unit });
            t.dragging = to.is_some();
            // It is known which characters these are as soon as they are here.
            if let Some(to) = to {
                t.words(to.page);
            }
        });
        to.is_some()
    }

    /// The pointer has moved while it is down.
    pub(super) fn choose_to(&mut self, point: (f32, f32)) {
        if self.texts(|t| t.dragging) != Some(true) {
            return;
        }
        let last = self.texts(|t| t.sheets.len()).unwrap_or(0).saturating_sub(1) as u32;
        let page = self.sheet_from(point.1 + self.scroll().1).min(last);
        let Some(to) = self.spot_on(page, point) else { return };
        self.texts(|t| {
            if let Some(chosen) = &mut t.chosen {
                chosen.to = to;
            }
        });
    }

    pub(super) fn is_choosing_paper(&self) -> bool {
        self.texts(|t| t.dragging) == Some(true)
    }

    /// The pointer is up again.
    pub(super) fn end_choosing(&mut self) {
        let ended = self.texts(|t| {
            t.chosen = t.chosen.filter(|c| !c.is_empty());
            std::mem::take(&mut t.dragging)
        });
        if ended == Some(true) {
            self.update_listens();
        }
    }

    pub(super) fn chosen_marks(&mut self) -> Vec<Rect> {
        let mut out = Vec::new();
        for (page, area) in self.sheets_in_sight() {
            let parts = self.texts(|t| t.marks(page)).unwrap_or_default();
            out.extend(parts.iter().map(|part| within(&area, part)));
        }
        out
    }

    pub(super) fn chosen_text(&self) -> Option<String> {
        self.texts(|t| t.text()).flatten()
    }

    /// Copies what is selected on pages that have to be read for that. It comes with
    /// [`follow_paper`](Self::follow_paper).
    pub(super) fn copy_from_paper(&mut self) -> bool {
        self.texts(Texts::copy) == Some(true)
    }

    /// The same as [`find`](Self::find), for a word that is folded. `false` if there is
    /// no file.
    pub(super) fn find_on_paper(&mut self, what: &str) -> bool {
        if self.texts(|t| t.search(what)).is_none() {
            return false;
        }
        if what.is_empty() {
            self.updates.push(Update::Found(Found::default()));
        }
        true
    }

    pub(super) fn step_on_paper(&mut self, back: bool) -> bool {
        if self.texts(|t| t.step(back)).is_none() {
            return false;
        }
        self.follow_paper();
        true
    }

    /// The marks for the matches on the pages in sight, and for the one the user has
    /// gone to. `None` if none is searched there.
    pub(super) fn found_on_paper(&mut self) -> Option<(Vec<Rect>, Vec<Rect>)> {
        self.texts(|t| t.is_searching()).filter(|on| *on)?;
        let (mut found, mut now) = (Vec::new(), Vec::new());
        for (page, area) in self.sheets_in_sight() {
            let (others, one) = self.texts(|t| t.found(page))?;
            found.extend(others.iter().map(|part| within(&area, part)));
            now.extend(one.iter().map(|part| within(&area, part)));
        }
        found.truncate(find::MARKS);
        Some((found, now))
    }

    /// Takes what is known of the pages by now: a text to be copied, matches, and where
    /// the one is that the user goes to.
    pub(super) fn follow_paper(&mut self) {
        let Some(copied) = self.texts(Texts::take) else { return };
        if let Some(text) = copied {
            self.updates.push(Update::Clipboard(text));
        }
        if self.texts(|t| t.is_searching()) != Some(true) {
            return;
        }
        let top = self.sheet_from(self.scroll().1);
        if let Some(Some(p)) = self.texts(|t| t.go_on(top)) {
            self.updates.push(Update::Found(Found { count: p.count, more: p.more, at: p.at }));
        }
        let Some((page, part)) = self.texts(Texts::reach).flatten() else { return };
        let Some(area) = self.sheet_area(page) else { return };
        // Without a place on it, the start of the page.
        let r = part.map_or(Rect::new(area.x, area.y, 1.0, 1.0), |part| within(&area, &part));
        let (at, most) = (self.scroll(), self.limits());
        let (width, height) = (self.view.borrow().viewport().width, self.height());
        let beside = r.x < at.0 || r.right() > at.0 + width;
        if beside || r.y < at.1 || r.bottom() > at.1 + height {
            let x = if beside { (r.x - width / 2.0).clamp(0.0, most.0) } else { at.0 };
            let y = (r.y + r.height / 2.0 - height / 2.0).clamp(0.0, most.1);
            self.updates.push(Update::ScrollTo(x, y));
        }
    }
}

/// Where a part of a page is that covers this area.
fn within(area: &Rect, part: &[f32; 4]) -> Rect {
    let [left, top, right, bottom] = *part;
    Rect::new(area.x + left * area.width, area.y + top * area.height, (right - left) * area.width, (bottom - top) * area.height)
}
