//! The end of a page in a process of its own. The process is not killed at once: it is
//! told, its scripts hear of it as in one process (`pagehide`, `visibilitychange`,
//! `unload`), and what it has written and not sent yet comes. For that it has
//! [`LAST_WORDS`]; one that takes longer loses the rest. All of it is waited for by the
//! thread of the page or one of its own, never by that of the window.
//!
//! What it writes is taken in by the thread that reads from it, see `help`. Of its
//! requests only those that outlive a page are still made (`sendBeacon`, `keepalive`), as
//! many as one page may leave behind; its dialogs are closed, and it leads nowhere.

use lean_shell::Left;

use super::*;

/// How long a process may take.
const LAST_WORDS: Duration = Duration::from_millis(200);
/// Most requests that it leaves behind, and most bytes of one, as `lean_shell` has it.
const MAX_LEFT: usize = 32;
const MAX_LEFT_BYTES: usize = 64 << 10;

/// Hears processes to their end, all at once. Whoever drops them ends them.
pub(super) fn see_off<'a>(processes: impl Iterator<Item = &'a mut Process>) {
    let end = Instant::now() + LAST_WORDS;
    let message: FromBrowser<Down> = Sent::Own(Down::Bye);
    let mut open: Vec<(&mut Process, usize)> = processes.filter(|p| p.port.send(0, &message).is_ok()).map(|p| (p, 0)).collect();
    for (process, left) in &mut open {
        // What had to wait for others does not any more.
        while let Some((_, want)) = process.turns.pop() {
            process.leave_behind(want, left);
        }
    }
    loop {
        open.retain_mut(|(process, left)| process.hear_out(left));
        if open.is_empty() || Instant::now() >= end {
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// The same on a thread, for a process of frames whose page goes on. It counts as one
/// until it has ended.
pub(super) fn see_off_later<T: Send + 'static>(mut process: Process, slot: T) {
    let left = Left::new();
    let run = move || {
        see_off(std::iter::once(&mut process));
        drop((process, slot, left));
    };
    // Without a thread it has no last words.
    let _ = std::thread::Builder::new().name("page end".into()).stack_size(128 << 10).spawn(lean_sys::same_job(run));
}

impl Process {
    /// Takes what is there of the last words. `false` once that was all.
    fn hear_out(&mut self, left: &mut usize) -> bool {
        loop {
            match self.from.try_recv() {
                Ok((_, (_, Up::Want(want)))) => self.leave_behind(want, left),
                // All else is of no use without the page.
                Ok(_) => {}
                Err(mpsc::TryRecvError::Empty) => return true,
                Err(mpsc::TryRecvError::Disconnected) => return false,
            }
        }
    }

    /// Makes a request whose answer nobody waits for.
    fn leave_behind(&self, want: Want, left: &mut usize) {
        if !want.outlives || want.stream || want.length > 0 || *left >= MAX_LEFT || want.body.len() > MAX_LEFT_BYTES {
            return;
        }
        // All pages together have a limit, too.
        let Some(counted) = Left::of_request() else { return };
        *left += 1;
        let documents = self.documents.clone();
        let run = move || {
            // The process hears nothing of it.
            let _ = documents.fetch(want);
            drop(counted);
        };
        let _ = std::thread::Builder::new().name("page-fetch".into()).spawn(lean_sys::same_job(run));
    }
}

impl Drop for Remote<'_> {
    /// When the page is over, not when its process is given up.
    fn drop(&mut self) {
        // Nobody reads the rest of the document.
        self.coming.stop();
        if self.process.mailbox.lock().quit {
            see_off(std::iter::once(&mut self.process).chain(self.far.processes()));
        }
    }
}
