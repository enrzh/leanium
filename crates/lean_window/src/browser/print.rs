//! Printing: the page makes a PDF file of itself, as for saving one, and that goes to the print
//! dialog instead of the downloads. The file is read in a process of its own, see
//! [`lean_shell::prints`]; whoever has the window shows the dialog, see [`Browser::take_print`].

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use lean_shell::download::{Offer, Save};
use lean_shell::prints::Prints;
use lean_shell::session::Command;

use super::Browser;
use crate::page::PageId;

/// A page that takes longer for its file saves it as any other.
const PATIENCE: Duration = Duration::from_secs(120);
/// Bytes of a file for the printer.
const MOST: usize = 256 << 20;

/// Something for the print dialog.
pub struct Print {
    /// What it is called.
    pub title: String,
    /// Its sheets.
    pub sheets: Prints,
}

type Opened = Arc<Mutex<Option<Result<Print, String>>>>;

#[derive(Default)]
pub(super) struct State {
    pub(super) backgrounds: bool,
    pub(super) percent: Option<u16>,
    /// The page whose file goes to the printer, and since when it is asked for that.
    asked: Option<(PageId, Instant)>,
    /// The file that is being opened.
    opening: Option<Opened>,
    ready: Option<Print>,
}

impl State {
    /// Whether this page is to be printed, for another window.
    pub(super) fn take_asked(&mut self, page: PageId) -> Option<(PageId, Instant)> {
        self.asked.take_if(|a| a.0 == page)
    }

    pub(super) fn put_asked(&mut self, asked: (PageId, Instant)) {
        self.asked = Some(asked);
    }
}

impl Browser {
    /// Prints the page in front, or saves it as a PDF file where there is no dialog.
    pub(super) fn print_page(&mut self, now: Instant) {
        let page = self.shown().map(|s| s.page.id);
        self.print.asked = page.filter(|_| self.options.prints).map(|p| (p, now));
        // What was filled in is on paper then, and nowhere else.
        self.make_paper(self.print.asked.is_none());
    }

    /// Saves the page in front as a PDF file.
    pub(super) fn save_paper(&mut self) {
        self.print.asked = None;
        self.make_paper(true);
    }

    fn make_paper(&mut self, keep: bool) {
        if let Some(s) = self.shown() {
            s.page.send(Command::PrintWith {
                keep,
                backgrounds: self.print.backgrounds,
                percent: self.print.percent.unwrap_or(100),
            });
        }
    }

    /// A page has something to be saved. Returns it if it is not what the printer waits for.
    pub(super) fn keep_from_printer(&mut self, page: Option<PageId>, what: Save, now: Instant) -> Option<Save> {
        let waits = self.print.asked.is_some_and(|(p, at)| Some(p) == page && now.saturating_duration_since(at) < PATIENCE);
        if let Save::Failed { why, .. } = &what {
            if waits {
                self.print.asked = None;
                self.tell(why.clone());
                return None;
            }
        }
        let Save::Take(offer) = &what else { return Some(what) };
        if !waits {
            return Some(what);
        }
        let answer = offer.take()?;
        if answer.mime() != "application/pdf" {
            return Some(Save::Take(Offer::from(answer)));
        }
        self.print.asked = None;
        let Some((name, _, bytes)) = answer.into_bytes(MOST) else {
            self.tell("This page is too large to be printed".into());
            return None;
        };
        let title = name.strip_suffix(".pdf").unwrap_or(&name).to_owned();
        let opened = Opened::default();
        self.print.opening = Some(opened.clone());
        let waker = self.waker.clone();
        // Another process reads it, which has to start first.
        let begun = std::thread::Builder::new().name("print".into()).spawn(move || {
            let print = Prints::open(bytes).map(|sheets| Print { title, sheets });
            *opened.lock().unwrap_or_else(PoisonError::into_inner) = Some(print);
            waker();
        });
        if begun.is_err() {
            self.print.opening = None;
        }
        None
    }

    pub(super) fn tend_print(&mut self) {
        let opened = self.print.opening.as_ref().and_then(|o| o.lock().unwrap_or_else(PoisonError::into_inner).take());
        let Some(opened) = opened else { return };
        self.print.opening = None;
        match opened {
            Ok(print) => {
                // The dialog hangs on the window, which has to be seen for that.
                self.leave_fullscreen();
                self.print.ready = Some(print);
            }
            Err(why) => self.tell(format!("This cannot be printed. {why}")),
        }
    }

    /// Something for the print dialog on this window.
    pub fn take_print(&mut self) -> Option<Print> {
        self.print.ready.take()
    }

    /// The dialog could not be shown.
    pub fn print_failed(&mut self) {
        self.tell("Something else is being printed".into());
        self.dirty = true;
    }
}
