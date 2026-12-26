//! The document of a page, or of a frame of another site, on its way to the process that
//! shows it. The browser has seen the head of the answer and knows that it is a page; from
//! then on its bytes go over as they come, on a thread of their own, as the thread of the page answers meanwhile what the
//! process asks for. That of a frame waits until there is a process for it.
//!
//! What waits here has a limit: that of the connection, and [a little](PageBody::next_piece)
//! that has come from the network. A process that does not read makes the server wait.

use std::sync::atomic::{AtomicBool, Ordering};

use lean_net::CancelHandle;
use lean_shell::session::PageBody;

use super::*;

/// How far that is, for the thread of the page.
#[derive(Default)]
pub(super) struct Way {
    going: AtomicBool,
    waits: AtomicBool,
}

impl Way {
    /// More may come.
    pub fn is_going(&self) -> bool {
        self.going.load(Ordering::Acquire)
    }

    /// The process has all that the server has sent, so it need not have anything to show.
    pub fn waits_for_server(&self) -> bool {
        self.waits.load(Ordering::Acquire)
    }
}

/// What goes over.
pub(super) enum Part {
    Bytes(Vec<u8>),
    /// That was all, or it has broken off for this reason.
    End(Option<String>),
}

/// Ends the request when it is dropped, if the document is not all there by then.
pub(super) struct Coming {
    cancel: CancelHandle,
}

impl Coming {
    /// `first` goes before the bytes, and `say` makes a message of each part, both with what
    /// they are about. `always`: the end is said also if nobody wants the rest.
    pub fn start(first: Option<(u64, Down)>, mut body: PageBody, port: Port, way: Arc<Way>, mailbox: Arc<Mailbox>, always: bool, say: impl Fn(Part) -> (u64, Down) + Send + 'static) -> Result<Coming, String> {
        let cancel = body.cancel_handle();
        let stop = cancel.clone();
        way.going.store(true, Ordering::Release);
        let theirs = way.clone();
        let run = move || {
            let next = |body: &mut PageBody| {
                theirs.waits.store(true, Ordering::Release);
                let piece = body.next_piece();
                theirs.waits.store(false, Ordering::Release);
                piece
            };
            let mut is_there = first.is_none_or(|first| hand(&port, first, &stop));
            while let Some(bytes) = is_there.then(|| next(&mut body)).flatten() {
                is_there = bytes.chunks(MAX_DATA).all(|piece| hand(&port, say(Part::Bytes(piece.to_vec())), &stop));
            }
            let is_told = is_there && hand(&port, say(Part::End(body.end().err())), &stop);
            if always && !is_told {
                hand_last(&port, say(Part::End(Some("nobody waits for the rest".into()))));
            }
            theirs.going.store(false, Ordering::Release);
            // The page may be quiet now.
            mailbox.lock().news = true;
            mailbox.wake.notify_one();
        };
        let thread = std::thread::Builder::new().name("page document".into()).stack_size(128 << 10);
        thread.spawn(lean_sys::same_job(run)).map_err(told).inspect_err(|_| way.going.store(false, Ordering::Release))?;
        Ok(Coming { cancel })
    }

    /// Nobody wants the rest.
    pub fn stop(&self) {
        self.cancel.cancel();
    }
}

impl Drop for Coming {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Waits for as long as the process does not read. `false` if it never will.
fn hand(port: &Port, (about, message): (u64, Down), stop: &CancelHandle) -> bool {
    let message: FromBrowser<Down> = Sent::Own(message);
    loop {
        if stop.is_cancelled() {
            return false;
        }
        match port.send(about, &message) {
            Err(SendError::Full) => {
                port.flush(Duration::from_millis(100));
            }
            sent => return sent.is_ok(),
        }
    }
}

/// The same for the last word, after that was stopped. A process that does not read for so
/// long has other worries.
fn hand_last(port: &Port, (about, message): (u64, Down)) {
    let message: FromBrowser<Down> = Sent::Own(message);
    let until = Instant::now() + Duration::from_secs(5);
    while matches!(port.send(about, &message), Err(SendError::Full)) && Instant::now() < until {
        port.flush(Duration::from_millis(100));
    }
}
