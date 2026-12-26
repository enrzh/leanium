//! PDF files. What comes out are the sizes of the pages and pictures of parts of
//! them, drawn when they are asked for.

use std::collections::HashSet;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use lean_ipc::media::{News, Order, MAX_PAPER, MAX_SHEET_AREA};
use lean_sys::papers::Cut;
use lean_sys::{Decodes, PageVec};

use crate::client::{lock, mind, Denied, Live, Slot, CROWDED};

/// Time to open a file.
const OPEN: Duration = Duration::from_secs(10);
/// Time to draw a part of a page. A row of a page process may take as long as a
/// few of these.
const DRAW: Duration = Duration::from_secs(7);
/// How often one part is tried again because the process has gone just then.
const AGAIN: u32 = 4;
/// After so many pages that end their process or keep it busy without end, the
/// file gets no other one.
const STRIKES: u32 = 3;

/// Why a file is not shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// It wants a password.
    Locked,
    /// It is no PDF file, or damaged.
    Damaged,
    /// It is longer than allowed.
    Large,
    /// The process has crashed, was killed or takes too long.
    Lost,
    /// There are too many processes now.
    Busy,
}

impl From<Denied> for Refused {
    fn from(why: Denied) -> Refused {
        match why {
            Denied::Unfit => Refused::Damaged,
            Denied::Busy => Refused::Busy,
            Denied::Lost => Refused::Lost,
        }
    }
}

type Bell = Box<dyn Fn() + Send + Sync>;

/// A PDF file, which is only ever looked at in a process of its own. That ends
/// when no page was drawn for a while, and there is a new one for the next. Any
/// thread may use it.
pub struct Paper {
    bytes: Arc<[u8]>,
    slot: Arc<Mutex<Slot>>,
    all: u32,
    sizes: Vec<(f32, f32)>,
    /// Pages that are not drawn again.
    failed: Mutex<HashSet<u32>>,
    strikes: AtomicU32,
    bell: OnceLock<Bell>,
}

fn open(bytes: &[u8]) -> Result<(Live, u32, Vec<(f32, f32)>), Refused> {
    let length = u32::try_from(bytes.len()).ok().filter(|n| *n as usize <= MAX_PAPER).ok_or(Refused::Large)?;
    if length == 0 {
        return Err(Refused::Damaged);
    }
    let mut live = Live::start(Decodes::Papers, CROWDED)?;
    let end = Instant::now() + OPEN;
    live.ask();
    let sent = live.send(end, Order::Paper(length)).and_then(|()| live.data(end, bytes));
    match sent.and_then(|()| live.next(end)) {
        Some(News::Sheets { all, sizes }) => Ok((live, all, sizes)),
        Some(News::Locked) => Err(Refused::Locked),
        Some(News::Nothing) => Err(Refused::Damaged),
        // It has ended, takes too long, or has said something wrong.
        _ => Err(Refused::Lost),
    }
}

impl Paper {
    /// Opens a file. Waits for that, some seconds at most.
    pub fn open(bytes: Arc<[u8]>) -> Result<Paper, Refused> {
        let (live, all, sizes) = open(&bytes)?;
        let slot = Arc::new(Mutex::new(Slot { live: Some(live), used: Some(Instant::now()) }));
        mind(&slot);
        Ok(Paper { bytes, slot, all, sizes, failed: Mutex::default(), strikes: AtomicU32::new(0), bell: OnceLock::new() })
    }

    /// The sizes of its pages as they are seen, in points. If it has very many
    /// these are the first ones.
    pub fn sizes(&self) -> &[(f32, f32)] {
        &self.sizes
    }

    /// How many pages it says it has.
    pub fn count(&self) -> u32 {
        self.all
    }

    /// Calls `bell` when a page turns out not to be shown. Only the first bell
    /// counts.
    pub fn watch(&self, bell: impl Fn() + Send + Sync + 'static) {
        let _ = self.bell.set(Box::new(bell));
    }

    /// How many pages could not be drawn.
    pub fn failed(&self) -> usize {
        lock(&self.failed).len()
    }

    /// Whether there will be no process for it any more. Then no page is drawn.
    pub fn is_lost(&self) -> bool {
        self.strikes.load(Ordering::Acquire) >= STRIKES
    }

    /// Number of the process that has it, if there is one now.
    pub fn process(&self) -> Option<u32> {
        lock(&self.slot).live.as_ref().map(Live::id)
    }

    fn give_up(&self, page: u32, strike: bool) {
        if strike {
            self.strikes.fetch_add(1, Ordering::AcqRel);
        }
        lock(&self.failed).insert(page);
        if let Some(bell) = self.bell.get() {
            bell();
        }
    }

    /// Draws a part of a page: premultiplied RGBA, clear where there is no page.
    /// Waits for that, and for others that draw. `None` if it cannot be drawn.
    pub fn draw(&self, page: u32, cut: &Cut) -> Option<PageVec<u8>> {
        if !cut.is_sound(MAX_SHEET_AREA) || page as usize >= self.sizes.len() {
            return None;
        }
        let bytes = usize::try_from(u64::from(cut.size.0) * u64::from(cut.size.1) * 4).ok()?;
        let mut slot = lock(&self.slot);
        // Those who have waited meanwhile for the lock hear of it here.
        if self.is_lost() || lock(&self.failed).contains(&page) {
            return None;
        }
        let bits = |v: (f32, f32)| [v.0.to_bits(), v.1.to_bits()];
        let order = Order::Sheet { number: page, page: bits(cut.page), corner: bits(cut.corner), size: [cut.size.0, cut.size.1] };
        let (mut new, mut crashed, mut out) = (false, false, None);
        for _ in 0..AGAIN {
            if slot.live.is_none() {
                match open(&self.bytes) {
                    // The same file has the same pages, unless the process lies.
                    Ok((live, _, sizes)) if sizes == self.sizes => {
                        slot.live = Some(live);
                        new = true;
                    }
                    // Another time.
                    Err(Refused::Busy) => return None,
                    _ => {
                        crashed = true;
                        break;
                    }
                }
            }
            let Some(live) = slot.live.as_mut() else { break };
            let mut into = PageVec::<u8>::zeroed(bytes);
            let end = Instant::now() + DRAW;
            live.ask();
            let done = live.send(end, order.clone()).and_then(|()| live.pieces(end, &mut into));
            if let Some(good) = done {
                (crashed, out) = (false, good.then_some(into));
                break;
            }
            // Ended by the browser before it was asked. That is not its fault.
            let dismissed = live.is_dismissed();
            slot.live = None;
            if dismissed {
                continue;
            }
            // Somebody may have killed it who does not mean this page, so there is
            // a second try. Not if it has taken all of its time.
            let once_more = !crashed && Instant::now() < end;
            crashed = true;
            if !once_more {
                break;
            }
        }
        slot.used = Some(Instant::now());
        drop(slot);
        if new {
            mind(&self.slot);
        }
        if out.is_none() {
            self.give_up(page, crashed);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_and_files_that_are_given_up() {
        let paper = Paper {
            bytes: Arc::from(&b""[..]),
            slot: Arc::new(Mutex::new(Slot { live: None, used: None })),
            all: 9,
            sizes: vec![(10.0, 10.0); 9],
            failed: Mutex::default(),
            strikes: AtomicU32::new(0),
            bell: OnceLock::new(),
        };
        let rung = Arc::new(AtomicU32::new(0));
        let theirs = rung.clone();
        paper.watch(move || {
            theirs.fetch_add(1, Ordering::Relaxed);
        });
        paper.give_up(1, false);
        (2..4).for_each(|n| paper.give_up(n, true));
        assert!(!paper.is_lost());
        paper.give_up(4, true);
        assert!(paper.is_lost());
        assert_eq!((paper.failed(), rung.load(Ordering::Relaxed)), (4, 4));
        let cut = Cut { page: (10.0, 10.0), corner: (0.0, 0.0), size: (10, 10) };
        assert!(paper.draw(5, &cut).is_none());
    }
}
