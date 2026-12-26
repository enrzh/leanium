//! The document of a page on its way to the process that shows it. The browser has seen the
//! head of the answer and knows that it is a page; from then on its bytes go over as they
//! come, on a thread of their own, as the thread of the page answers meanwhile what the
//! process asks for.
//!
//! What waits here has a limit: that of the connection, and [a little](PageBody::next_piece)
//! that has come from the network. A process that does not read makes the server wait, and
//! one that does so for long is given up with its connection.

use std::sync::atomic::AtomicBool;

use lean_net::CancelHandle;
use lean_shell::session::PageBody;

use super::*;

/// Ends the request when it is dropped, if the document is not all there by then.
pub(super) struct Coming {
    cancel: CancelHandle,
}

impl Coming {
    /// `on` is set for as long as the document arrives.
    pub fn start(mut body: PageBody, port: Port, on: Arc<AtomicBool>, mailbox: Arc<Mailbox>) -> Result<Coming, String> {
        let cancel = body.cancel_handle();
        let stop = cancel.clone();
        on.store(true, Ordering::Release);
        let theirs = on.clone();
        let run = move || {
            let whole = loop {
                match body.next_piece() {
                    Some(bytes) if bytes.chunks(MAX_DATA).all(|piece| send(&port, 0, Down::Data(piece.to_vec())).is_ok()) => {}
                    // Nobody is there any more.
                    Some(_) => break false,
                    None => break true,
                }
            };
            if whole && !stop.is_cancelled() {
                let _ = send(&port, 0, Down::All(body.end().err()));
            }
            theirs.store(false, Ordering::Release);
            mailbox.lock().news = true;
            mailbox.wake.notify_one();
        };
        let thread = std::thread::Builder::new().name("page document".into()).stack_size(128 << 10);
        thread.spawn(lean_sys::same_job(run)).map_err(told).inspect_err(|_| on.store(false, Ordering::Release))?;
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
