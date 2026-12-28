//! Printing: the page makes a PDF file of itself, as for saving one, and that goes to the print
//! dialog instead of the downloads. The file is read in a process of its own, see
//! [`lean_shell::prints`]; whoever has the window shows the dialog, see [`Browser::take_print`].

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use lean_shell::download::Save;
use lean_shell::prints::Prints;
use lean_shell::session::Command;

use super::Browser;
use crate::page::PageId;

/// Discard late print replies.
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
    asked: Option<(PageId, Instant, u64, bool)>,
    /// The file that is being opened.
    opening: Option<Opened>,
    ready: Option<Print>,
}

impl State {
    fn complete(&mut self, page: Option<PageId>, job: u64) -> Option<(Instant, bool)> {
        let (_, at, _, keep) = self.asked.take_if(|a| Some(a.0) == page && a.2 == job)?;
        Some((at, keep))
    }

    /// Whether this page is to be printed, for another window.
    pub(super) fn take_asked(&mut self, page: PageId) -> Option<(PageId, Instant, u64, bool)> {
        self.asked.take_if(|a| a.0 == page)
    }

    pub(super) fn put_asked(&mut self, asked: (PageId, Instant, u64, bool)) {
        self.asked = Some(asked);
    }
}

impl Browser {
    /// Prints the page in front, or saves it as a PDF file where there is no dialog.
    pub(super) fn print_page(&mut self, now: Instant) {
        self.make_paper(!self.options.prints, now);
    }

    /// Saves the page in front as a PDF file.
    pub(super) fn save_paper(&mut self) {
        self.make_paper(true, Instant::now());
    }

    fn make_paper(&mut self, keep: bool, now: Instant) {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let Some(page) = self.shown().map(|s| s.page.id) else { return };
        if self.print.asked.is_some() || self.print.opening.is_some() {
            return self.print_failed();
        }
        let job = NEXT.fetch_add(1, Ordering::Relaxed);
        self.print.asked = Some((page, now, job, keep));
        if let Some(s) = self.shown() {
            s.page.send(Command::PrintWith {
                job,
                keep,
                backgrounds: self.print.backgrounds,
                percent: self.print.percent.unwrap_or(100),
            });
        }
    }

    pub(super) fn keep_from_printer(&mut self, page: Option<PageId>, job: u64, what: Save, now: Instant) -> Option<Save> {
        let (at, keep) = self.print.complete(page, job)?;
        if now.saturating_duration_since(at) >= PATIENCE {
            self.tell("Printing timed out".into());
            return None;
        }
        if let Save::Failed { why, .. } = &what {
            self.tell(why.clone());
            return None;
        }
        if keep { return Some(what); }
        let Save::Take(offer) = what else { return None };
        let answer = offer.take()?;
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
            self.tell("Could not start the print reader".into());
        }
        None
    }

    pub(super) fn tend_print(&mut self) {
        if self.print.asked.take_if(|a| a.1.elapsed() >= PATIENCE).is_some() {
            self.tell("Printing timed out".into());
        }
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

#[test]
fn print_replies_must_match_page_and_job() {
    let mut state = State::default();
    let now = Instant::now();
    state.asked = Some((4, now, 7, false));
    assert_eq!(state.complete(Some(4), 6), None);
    assert_eq!(state.complete(Some(5), 7), None);
    assert_eq!(state.complete(Some(4), 7), Some((now, false)));
    assert_eq!(state.complete(Some(4), 7), None);
}
