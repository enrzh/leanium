//! How many decoder processes there may be, for each page and for all. A page is
//! a job ([`lean_sys::Job`]): the threads of its frames have that of the page
//! around them.
//!
//! Films, sounds and PDF files are counted together, pictures by themselves, as these take
//! only a moment and must not wait for a film to end. Of the seats for films and
//! sounds the last ones are only for pages that have few, so that some pages
//! with many films cannot keep another tab from playing one.
//!
//! What a page in a process of its own asks for ([`crate::relay`]) is counted
//! here, too, in the browser, on a thread with the job of the page. That process
//! counts its own as well, so that it ends what is idle before it asks for more.
//! What is idle there and is needed for another page is ended from here.

use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use lean_sys::{current_job, Decodes};

use crate::client::{lock, make_room};

/// Processes for films, sounds and PDF files, and how many of them one page may have.
const MEDIA: usize = 40;
const MEDIA_OF_PAGE: usize = 20;
/// The last seats, and what a page may have at most to get one of them.
const LAST: usize = 12;
const FEW: usize = 4;
/// Processes for pictures. Callers decode 4 at once, and 4 wait for another one.
const PICTURES: usize = 8;
const PICTURES_OF_PAGE: usize = 4;
/// How often who waits looks for processes that have become idle.
const AGAIN: Duration = Duration::from_millis(250);

/// Why there is no seat.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Full {
    /// The page has its share.
    Page,
    /// All are taken.
    All,
}

struct Taken {
    number: u64,
    job: u64,
    picture: bool,
    /// Once it is there.
    process: Option<u32>,
}

struct Seats {
    last: u64,
    taken: Vec<Taken>,
}

static SEATS: Mutex<Seats> = Mutex::new(Seats { last: 0, taken: Vec::new() });
static FREED: Condvar = Condvar::new();

impl Seats {
    fn take(&mut self, picture: bool, job: u64) -> Result<u64, Full> {
        let of_kind = || self.taken.iter().filter(move |t| t.picture == picture);
        let (all, own) = (of_kind().count(), of_kind().filter(|t| t.job == job).count());
        let (most, share) = if picture { (PICTURES, PICTURES_OF_PAGE) } else { (MEDIA, MEDIA_OF_PAGE) };
        if all >= most {
            return Err(Full::All);
        }
        if own >= share || !picture && all >= MEDIA - LAST && own >= FEW {
            return Err(Full::Page);
        }
        self.last += 1;
        self.taken.push(Taken { number: self.last, job, picture, process: None });
        Ok(self.last)
    }

    fn free(&mut self, number: u64) {
        self.taken.retain(|t| t.number != number);
    }

    fn of(&mut self, number: u64) -> Option<&mut Taken> {
        self.taken.iter_mut().find(|t| t.number == number)
    }
}

/// The right to one process, for the page of the current thread.
pub(crate) struct Seat(u64);

impl Seat {
    /// Ends idle processes if it has to, and waits so long for a seat.
    pub fn take(what: Decodes, patience: Duration) -> Option<Seat> {
        let (job, end) = (current_job(), Instant::now() + patience);
        let mut tried = false;
        loop {
            let mut seats = lock(&SEATS);
            let full = match seats.take(what == Decodes::Pictures, job) {
                Ok(number) => return Some(Seat(number)),
                Err(full) => full,
            };
            if !tried {
                // The processes that end there give their seats back.
                drop(seats);
                // One that has its share does not take from others.
                make_room(what, (full == Full::Page).then_some(job));
                tried = true;
                continue;
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            drop(FREED.wait_timeout(seats, left.min(AGAIN)));
            tried = false;
        }
    }

    /// The process that has it, 0 if the browser has that. The number is forgotten
    /// with what this returns.
    pub fn list(&self, process: u32) -> Listed {
        if let Some(own) = lock(&SEATS).of(self.0) {
            own.process = (process != 0).then_some(process);
        }
        Listed(self.0)
    }

    /// It is one of the page of the current thread from now on, even if that has
    /// its share: there is no new process.
    pub fn take_over(&self) {
        let job = current_job();
        if let Some(own) = lock(&SEATS).of(self.0) {
            own.job = job;
        }
    }

    /// Whether it is one of this page.
    pub fn is_of(&self, job: u64) -> bool {
        lock(&SEATS).of(self.0).is_some_and(|own| own.job == job)
    }
}

impl Drop for Seat {
    fn drop(&mut self) {
        lock(&SEATS).free(self.0);
        FREED.notify_all();
    }
}

/// A process that can be asked for its memory.
pub(crate) struct Listed(u64);

impl Drop for Listed {
    fn drop(&mut self) {
        if let Some(own) = lock(&SEATS).of(self.0) {
            own.process = None;
        }
    }
}

/// Bytes that the processes hold which work for the job of the current thread,
/// that is, for one page. What the services of the system hold for them is not
/// known.
pub fn memory() -> usize {
    let job = current_job();
    let own: Vec<u32> = lock(&SEATS).taken.iter().filter(|t| t.job == job).filter_map(|t| t.process).collect();
    let bytes: u64 = own.into_iter().filter_map(lean_sys::footprint_of).fold(0, u64::saturating_add);
    usize::try_from(bytes).unwrap_or(usize::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Takes seats until there is none for this page.
    fn fill(seats: &mut Seats, picture: bool, job: u64) -> (Vec<u64>, Full) {
        let mut got = Vec::new();
        loop {
            match seats.take(picture, job) {
                Ok(number) => got.push(number),
                Err(full) => return (got, full),
            }
        }
    }

    #[test]
    fn a_page_gets_its_share_and_others_get_theirs() {
        let mut seats = Seats { last: 0, taken: Vec::new() };
        let (first, full) = fill(&mut seats, false, 1);
        assert_eq!((first.len(), full), (MEDIA_OF_PAGE, Full::Page));
        // A second one with many leaves the last seats alone.
        let (second, full) = fill(&mut seats, false, 2);
        assert_eq!((first.len() + second.len(), full), (MEDIA - LAST, Full::Page));
        // These are for who has few.
        for job in 3..3 + (LAST / FEW) as u64 {
            assert_eq!(fill(&mut seats, false, job).0.len(), FEW);
        }
        assert_eq!(seats.take(false, 99), Err(Full::All));
        // Pictures do not wait for films.
        let (pictures, full) = fill(&mut seats, true, 1);
        assert_eq!((pictures.len(), full), (PICTURES_OF_PAGE, Full::Page));
        assert!(seats.take(true, 2).is_ok());
        // What the first page gives back others can have.
        first.into_iter().for_each(|n| seats.free(n));
        assert!(seats.take(false, 99).is_ok() && seats.take(false, 1).is_ok());
    }
}
