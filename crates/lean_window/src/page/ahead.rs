//! The process of a page is started while its document is still being fetched, so the
//! first picture does not wait for both one after the other. It knows nothing of the page
//! before that has come: what it may have is decided then, as if it had been started then.
//!
//! No process is kept for pages that nobody has asked for. One whose document turns out to
//! be a file, an error or nothing at all is ended again.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};

use lean_ipc::helper::Helper;
use lean_ipc::{Port, Receiver};

use super::remote::start_program;
use super::Mailbox;

/// A process that waits for its first message.
pub(super) type Begun = (Helper, Port, Receiver);

/// One that is being started.
pub(super) struct Ahead {
    begun: mpsc::Receiver<Result<Begun, String>>,
    wanted: Arc<AtomicBool>,
}

impl Ahead {
    /// `open` is held until the process has ended or somebody has it. `None` if there is
    /// no thread for it: then it is started later.
    pub fn start(program: Option<PathBuf>, instance: u32, mailbox: Arc<Mailbox>, open: Arc<()>) -> Option<Ahead> {
        let (to, begun) = mpsc::channel();
        let wanted = Arc::new(AtomicBool::new(true));
        let still = wanted.clone();
        let run = move || {
            let _open = open;
            let process = start_program(program.as_deref(), instance, || still.load(Ordering::Acquire) && !mailbox.lock().quit);
            // If nobody waits any more, the process ends with this.
            drop(to.send(process));
        };
        let thread = std::thread::Builder::new().name("page start".into()).stack_size(256 << 10);
        thread.spawn(lean_sys::same_job(run)).ok()?;
        Some(Ahead { begun, wanted })
    }

    /// Waits until it has started, which has a limit of its own.
    pub fn take(self) -> Result<Begun, String> {
        self.begun.recv().unwrap_or_else(|_| Err("the page process was not started".into()))
    }
}

impl Drop for Ahead {
    fn drop(&mut self) {
        self.wanted.store(false, Ordering::Release);
    }
}
