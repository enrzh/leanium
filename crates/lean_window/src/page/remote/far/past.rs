//! The history of a far frame over changes of site. A process knows the documents that it
//! has shown in the frame itself, and says when that is not enough. The browser knows
//! where the frame was in other processes, and what comes before that is known around
//! the frame. Neither process hears where the frame was in between.
//!
//! An entry is an address and nothing else: the document is fetched again, without what
//! was sent to it at first, and judged like any other. For each stay in a process there
//! is one, the last document there.

use super::*;

/// Most entries of a frame.
const MOST: usize = 50;

#[derive(Default)]
pub(super) struct Past {
    urls: Vec<String>,
    /// Where it is.
    at: usize,
    /// An entry is being fetched.
    under_way: bool,
}

impl Past {
    /// Where so many entries lead to, or how far it is beyond the ends.
    fn find(&self, by: i32) -> Result<usize, i32> {
        let to = self.at as i64 + i64::from(by);
        match usize::try_from(to).ok().filter(|to| *to < self.urls.len()) {
            Some(to) => Ok(to),
            None => {
                let beyond = if to < 0 { to } else { to - self.urls.len() as i64 + 1 };
                Err(i32::try_from(beyond).unwrap_or(by))
            }
        }
    }

    /// The frame has left `left` and is at `url` now: the entry `at`, or a new one.
    fn note(&mut self, left: Option<String>, at: Option<usize>, url: String) {
        self.under_way = false;
        if let (Some(entry), Some(left)) = (self.urls.get_mut(self.at), left) {
            *entry = left;
        }
        if let Some((at, entry)) = at.and_then(|at| Some((at, self.urls.get_mut(at)?))) {
            *entry = url;
            self.at = at;
            return;
        }
        self.urls.truncate(self.at + 1);
        self.urls.push(url);
        if self.urls.len() > MOST {
            self.urls.remove(0);
        }
        self.at = self.urls.len() - 1;
    }
}

impl Far {
    /// A document has come for a frame: for the entry `at`, or for a new one.
    pub(super) fn remember(&mut self, number: u32, at: Option<usize>, landed: &Landed) {
        let left = self.address(number);
        if let Some(frame) = self.frames.get_mut(&number) {
            frame.past.note(left, at, landed.whole.url.clone());
        }
    }

    /// A replacement keeps both neighbours of the current entry.
    pub(super) fn replacement(&self, number: u32) -> Option<usize> {
        self.frames.get(&number).map(|frame| frame.past.at)
    }

    /// The address of the document that is in a frame.
    fn address(&self, number: u32) -> Option<String> {
        let frame = self.frames.get(&number).filter(|f| f.open)?;
        let judge = self.site(frame.site)?.documents.get_in(frame.room, frame.document)?;
        Some(judge.url().to_owned())
    }

    /// Keeps the address of what is in a frame, which will be empty for a while.
    pub(super) fn keep_address(&mut self, number: u32) {
        let address = self.address(number);
        if let (Some(frame), Some(address)) = (self.frames.get_mut(&number), address) {
            // An entry that is on its way comes too late.
            frame.past.under_way = false;
            if let Some(entry) = frame.past.urls.get_mut(frame.past.at) {
                *entry = address;
            }
        }
    }

    /// Fetches what was in a frame that is empty.
    pub(super) fn ask_again(&mut self, number: u32) {
        let Some(frame) = self.frames.get(&number).filter(|f| !f.past.under_way) else { return };
        let at = frame.past.at;
        match frame.past.urls.get(at).cloned() {
            Some(url) => self.fetch_entry(number, at, url),
            None => self.fail(number, "its address is not known"),
        }
    }

    /// The process of a frame wants it to go back or on, further than it knows.
    pub(super) fn travel(&mut self, number: u32, by: i32) {
        let Some(frame) = self.frames.get_mut(&number).filter(|f| f.open && !f.past.under_way) else { return };
        let (at, url) = match frame.past.find(by) {
            Ok(at) if at == frame.past.at => return,
            Ok(at) => (at, frame.past.urls[at].clone()),
            Err(beyond) => return self.say_up(number, Word::Travel(beyond)),
        };
        self.fetch_entry(number, at, url);
    }

    fn fetch_entry(&mut self, number: u32, at: usize, url: String) {
        let Some(turn) = self.loading.take(1) else { return };
        let Some(frame) = self.frames.get_mut(&number) else { return };
        let (around, dock) = (frame.around.clone(), self.dock.clone());
        frame.past.under_way = true;
        let run = move || {
            let landed = around.again(&url);
            let origin = landed.as_ref().map(|l| l.judge.origin()).ok().filter(|o| o != "null").unwrap_or_default();
            drop(turn);
            dock.leave(To::Back(number, at), Away { from: None, replace: false, around, room: None, landed, origin });
        };
        let spawned = std::thread::Builder::new().name("frame history".into()).spawn(run);
        if spawned.is_err() {
            if let Some(frame) = self.frames.get_mut(&number) {
                frame.past.under_way = false;
            }
        }
    }

    /// An entry of the history of a frame has come. If nothing has, the frame stays as it
    /// is, and so it does if it has gone elsewhere meanwhile.
    pub(super) fn come_back(&mut self, number: u32, at: usize, away: Away, carried: Option<Taken>) {
        let Some(frame) = self.frames.get_mut(&number) else { return };
        if !std::mem::take(&mut frame.past.under_way) {
            return;
        }
        match &away.landed {
            Ok(landed) => {
                self.remember(number, Some(at), landed);
                self.show_next(number, away, carried);
            }
            // There is nothing else to show.
            Err(why) if frame.waits => self.fail(number, why),
            Err(why) => eprintln!("leanium-window: a frame does not go back: {why}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_history_goes_back_and_on() {
        let mut past = Past::default();
        past.note(None, None, "a".into());
        past.note(Some("a2".into()), None, "b".into());
        past.note(None, None, "c".into());
        assert_eq!((past.find(-1), past.find(-2), past.find(-4), past.find(1), past.find(i32::MIN)), (Ok(1), Ok(0), Err(-2), Err(1), Err(i32::MIN + 2)));
        past.note(None, Some(0), "a2".into());
        assert_eq!((past.find(2), past.find(-1)), (Ok(2), Err(-1)));
        past.note(None, None, "d".into());
        assert_eq!((past.urls.join(" ").as_str(), past.at), ("a2 d", 1));
        (0..100).for_each(|_| past.note(None, None, "e".into()));
        assert_eq!((past.urls.len(), past.at), (MOST, MOST - 1));
    }
}
