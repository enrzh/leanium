//! A tab that shows a PDF file, see [`paper_page`](crate::paper_page): its link that
//! saves the file, and what it says when a page cannot be drawn.

use super::clicked::Clicked;
use super::*;
use crate::download::Offer;
use crate::paper_page;

impl PageSession<'_> {
    /// The file that the document shows, to be saved. The browser has it already, so
    /// it is not sent for again.
    pub(super) fn paper_file(&self, touched: Option<Instant>) -> Option<Answer> {
        let services = self.services.borrow();
        let paper = services.paper.as_ref()?;
        Some(Answer::of(&paper.name, paper_page::MIME, paper.bytes.to_vec(), touched).made_in(&self.security))
    }

    /// Whether a link is the one that saves the file.
    pub(super) fn save_paper(&mut self, clicked: &Clicked) -> bool {
        if clicked.whole.as_ref().is_none_or(|u| u.as_str() != paper_page::SAVE) {
            return false;
        }
        let touched = self.services.borrow().just_touched();
        let Some(file) = self.paper_file(touched) else { return false };
        if !self.sandboxed("allow-downloads") {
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
}
