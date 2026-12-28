//! PDF files. What comes out are the sizes of the pages, pictures of parts of them,
//! drawn when they are asked for, and the text of a page with its links.

use std::collections::HashSet;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use lean_ipc::media::fields::{Field, Notes, BYTES, REVISION};
use lean_ipc::media::{News, Order, To, Words, MAX_PAPER, MAX_SHEET_AREA};
use lean_sys::papers::Cut;
use lean_sys::{Decodes, PageVec};

use crate::client::{lock, mind, Denied, Live, Slot, CROWDED};

/// Time to open a file.
const OPEN: Duration = Duration::from_secs(10);
/// Time to draw a part of a page. A row of a page process may take as long as a
/// few of these.
const DRAW: Duration = Duration::from_secs(7);
/// Time to read the text of a page.
const READ: Duration = Duration::from_secs(5);
/// How often one part is tried again because the process has gone just then.
const AGAIN: u32 = 4;
/// After so many pages that end their process or keep it busy without end, the
/// file gets no other one. After so many whose text does that, no text is read.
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
    /// The form, as it was told when the file was opened.
    notes: Notes,
    fields: Vec<Field>,
    sizes: Vec<(f32, f32)>,
    /// Pages that are not drawn again.
    failed: Mutex<HashSet<u32>>,
    /// Pages whose text is not read again.
    mute: Mutex<HashSet<u32>>,
    strikes: AtomicU32,
    bell: OnceLock<Bell>,
}

/// What is told first: how many pages there are, the sizes of the first ones, and whether there
/// is a form.
type Told = (u32, Vec<(f32, f32)>, bool);

fn open(bytes: &[u8]) -> Result<(Live, Told), Refused> {
    let length = u32::try_from(bytes.len()).ok().filter(|n| *n as usize <= MAX_PAPER).ok_or(Refused::Large)?;
    if length == 0 {
        return Err(Refused::Damaged);
    }
    let mut live = Live::start(Decodes::Papers, CROWDED)?;
    let end = Instant::now() + OPEN;
    live.ask();
    let sent = live.send(end, Order::Paper(length)).and_then(|()| live.data(end, bytes));
    match sent.and_then(|()| live.next(end)) {
        Some(News::Sheets { all, sizes, form }) => Ok((live, (all, sizes, form))),
        Some(News::Locked) => Err(Refused::Locked),
        Some(News::Nothing) => Err(Refused::Damaged),
        // It has ended, takes too long, or has said something wrong.
        _ => Err(Refused::Lost),
    }
}

impl Paper {
    /// Opens a file. Waits for that, some seconds at most.
    pub fn open(bytes: Arc<[u8]>) -> Result<Paper, Refused> {
        let (live, (all, sizes, form)) = open(&bytes)?;
        let slot = Arc::new(Mutex::new(Slot { live: Some(live), used: Some(Instant::now()) }));
        mind(&slot);
        let (notes, fields) = (Notes::default(), Vec::new());
        let mut paper =
            Paper { bytes, slot, all, notes, fields, sizes, failed: Mutex::default(), mute: Mutex::default(), strikes: AtomicU32::new(0), bell: OnceLock::new() };
        if form {
            (paper.notes, paper.fields) = paper.read_form();
        }
        Ok(paper)
    }

    /// Asks for the form. Without an answer the pages are shown all the same.
    fn read_form(&self) -> (Notes, Vec<Field>) {
        let told = self.ask(lock(&self.slot), &Order::Fields, READ, |live, end| match live.next(end)? {
            News::Fields(notes, fields) => Some((notes, fields)),
            _ => None,
        });
        // One that is on no page is a lie.
        let sound = |told: &(Notes, Vec<Field>)| told.1.iter().all(|f| (f.page as usize) < self.sizes.len());
        told.ok().filter(sound).unwrap_or((Notes { unread: true, ..Notes::default() }, Vec::new()))
    }

    /// The fields of its form that can be filled in, in the order in which one goes through them.
    pub fn fields(&self) -> &[Field] {
        &self.fields
    }

    /// What the user has to know of the form.
    pub fn notes(&self) -> Notes {
        self.notes
    }

    /// The file with other values, one for each of [`fields`](Self::fields). With those that it
    /// has it is the file itself. Waits for that. `None` if it cannot be made; what the process
    /// has made was read once more there, and has these values.
    pub fn filled(&self, values: Vec<String>) -> Option<Vec<u8>> {
        if values.len() != self.fields.len() {
            return None;
        }
        if values.iter().zip(&self.fields).all(|(value, f)| *value == f.value) {
            return Some(self.bytes.to_vec());
        }
        if values.iter().any(|s| s.len() > BYTES) || values.iter().map(|s| s.len() + 4).sum::<usize>() + 4 > REVISION {
            return None;
        }
        let heard = self.ask(lock(&self.slot), &Order::Fill(values), DRAW, |live, end| match live.next(end)? {
            News::Revision(bytes) if !bytes.is_empty() => Some(Some(bytes)),
            News::Nothing => Some(None),
            _ => None,
        });
        let revision = heard.ok()??;
        Some([&self.bytes[..], &revision[..]].concat())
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
        // The printer can request a sheet beyond the initial batch of dimensions.
        if !cut.is_sound(MAX_SHEET_AREA) || page >= self.all {
            return None;
        }
        let bytes = usize::try_from(u64::from(cut.size.0) * u64::from(cut.size.1) * 4).ok()?;
        let slot = lock(&self.slot);
        // Those who have waited meanwhile for the lock hear of it here.
        if self.is_lost() || lock(&self.failed).contains(&page) {
            return None;
        }
        let bits = |v: (f32, f32)| [v.0.to_bits(), v.1.to_bits()];
        let order = Order::Sheet { number: page, page: bits(cut.page), corner: bits(cut.corner), size: [cut.size.0, cut.size.1] };
        let out = self.ask(slot, &order, DRAW, |live, end| {
            let mut into = PageVec::<u8>::zeroed(bytes);
            live.pieces(end, &mut into).map(|good| good.then_some(into))
        });
        match out {
            Ok(Some(pixels)) => return Some(pixels),
            // Another time.
            Err(Refused::Busy) => return None,
            Ok(None) => self.give_up(page, false),
            Err(why) => self.give_up(page, why == Refused::Lost),
        }
        None
    }

    /// What can be read on a page, and its links. Waits for that, and for others that
    /// draw. `None` if there is nothing to be had. A page whose text cannot be read is
    /// drawn all the same.
    pub fn words(&self, page: u32) -> Option<Words> {
        if page as usize >= self.sizes.len() {
            return None;
        }
        let slot = lock(&self.slot);
        let is_mute = |mute: &HashSet<u32>| mute.len() >= STRIKES as usize || mute.contains(&page);
        if self.is_lost() || is_mute(&lock(&self.mute)) {
            return None;
        }
        let heard = self.ask(slot, &Order::Words(page), READ, |live, end| match live.next(end)? {
            News::Words(words) => Some(Some(words)),
            News::Nothing => Some(None),
            _ => None,
        });
        if heard == Err(Refused::Lost) {
            lock(&self.mute).insert(page);
        }
        let mut words = heard.ok()??;
        let count = self.sizes.len();
        words.links.retain(|link| !matches!(link.to, To::Sheet(number, _) if number as usize >= count));
        Some(words)
    }

    /// Asks the process, and a new one if it has gone meanwhile. `hear` takes the
    /// answer; after `None` the process must go. [`Refused::Busy`]: there is no room for
    /// a process now; [`Refused::Lost`]: it has ended because of this, or so it seems.
    fn ask<T>(
        &self,
        mut slot: MutexGuard<'_, Slot>,
        order: &Order,
        time: Duration,
        mut hear: impl FnMut(&mut Live, Instant) -> Option<T>,
    ) -> Result<T, Refused> {
        let (mut new, mut crashed, mut out) = (false, false, None);
        for _ in 0..AGAIN {
            if slot.live.is_none() {
                match open(&self.bytes) {
                    // The same file has the same pages, unless the process lies.
                    Ok((live, (_, sizes, _))) if sizes == self.sizes => {
                        slot.live = Some(live);
                        new = true;
                    }
                    Err(Refused::Busy) => return Err(Refused::Busy),
                    _ => {
                        crashed = true;
                        break;
                    }
                }
            }
            let Some(live) = slot.live.as_mut() else { break };
            let end = Instant::now() + time;
            live.ask();
            out = live.send(end, order.clone()).and_then(|()| hear(live, end));
            if out.is_some() {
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
        out.ok_or(if crashed { Refused::Lost } else { Refused::Damaged })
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
            notes: Notes::default(),
            fields: Vec::new(),
            sizes: vec![(10.0, 10.0); 9],
            failed: Mutex::default(),
            mute: Mutex::default(),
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
