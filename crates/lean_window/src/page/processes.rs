//! One list for the browser, including private windows. A start owns its entry
//! before the greeting. Ownership moves with the helper through handoff and
//! goodbye, so a failed start or cancelled navigation needs no special cleanup.

use std::os::unix::process::ExitStatusExt;
use std::process::ExitStatus;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use lean_ipc::helper::Helper;

type Entry = OnceLock<u32>;

#[derive(Clone, Debug, Default)]
pub(crate) struct Processes(Arc<Mutex<Vec<Weak<Entry>>>>);

pub(super) struct Starting(Arc<Entry>);

// Fields drop in order. Keep the entry until Helper has killed and reaped the child.
pub(super) struct Registered {
    helper: Helper,
    entry: Option<Starting>,
}

impl Registered {
    pub(super) fn id(&self) -> u32 {
        self.helper.id()
    }

    /// EOF can precede waitpid by a moment. Only the broker waits, and
    /// only after the connection is gone. Drop still kills a live helper.
    pub(super) fn disconnected(&mut self) -> String {
        let start = Instant::now();
        let why = loop {
            match self.helper.ended() {
                Ok(Some(status)) => {
                    // The PID can be reused as soon as waitpid succeeds.
                    self.entry = None;
                    break cause(status);
                }
                Ok(None) if start.elapsed() < Duration::from_millis(50) => {
                    std::thread::sleep(Duration::from_millis(2));
                }
                Ok(None) => {
                    return format!("page process {} closed IPC while still running", self.id())
                }
                Err(_) => break "exit status unavailable".into(),
            }
        };
        format!("the page process {} has ended ({why})", self.id())
    }
}

impl Drop for Registered {
    fn drop(&mut self) {
        // A failed write can reach the broker before the reader sees EOF.
        if self.entry.is_some() {
            if let Ok(Some(status)) = self.helper.ended() {
                self.entry = None;
                if !status.success() {
                    eprintln!(
                        "leanium-window: page process {} ended ({})",
                        self.id(),
                        cause(status)
                    );
                }
            }
        }
    }
}

fn cause(status: ExitStatus) -> String {
    match (status.signal(), status.code()) {
        (Some(signal), _) => format!("signal {signal}"),
        (_, Some(code)) => format!("exit code {code}"),
        _ => "unknown exit status".into(),
    }
}

impl Starting {
    pub(super) fn register(self, helper: Helper) -> Registered {
        let _ = self.0.set(helper.id());
        Registered {
            helper,
            entry: Some(self),
        }
    }
}

impl Processes {
    pub(super) fn start(&self) -> Starting {
        let entry = Arc::new(Entry::new());
        let mut all = self.0.lock().unwrap_or_else(|e| e.into_inner());
        all.retain(|p| p.strong_count() != 0);
        all.push(Arc::downgrade(&entry));
        Starting(entry)
    }

    pub(crate) fn totals(&self) -> (usize, usize) {
        self.measure(lean_sys::footprint_of)
    }

    fn measure(&self, read: impl Fn(u32) -> Option<u64>) -> (usize, usize) {
        // No system calls under the lock. A missing measurement doesn't
        // remove a process or turn it into a second charge on the next poll.
        let entries = self.0.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let mut count = 0;
        let mut bytes = 0usize;
        for entry in entries {
            let Some(pid) = entry.upgrade().and_then(|p| p.get().copied()) else {
                continue;
            };
            let size = read(pid);
            // The PID might have been recycled while we were sampling.
            if entry.strong_count() != 0 {
                count += 1;
                if let Some(size) = size {
                    bytes = bytes.saturating_add(usize::try_from(size).unwrap_or(usize::MAX));
                }
            }
        }
        (count, bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_signal_is_distinct_from_an_exit_code() {
        assert_eq!(cause(ExitStatus::from_raw(6)), "signal 6");
        assert_eq!(cause(ExitStatus::from_raw(6 << 8)), "exit code 6");
        assert_eq!(cause(ExitStatus::from_raw(0)), "exit code 0");
    }

    #[test]
    fn reaping_during_a_sample_does_not_charge_a_reused_pid() {
        let processes = Processes::default();
        let child = processes.start();
        child.0.set(42).unwrap();
        let live = std::cell::Cell::new(Some(child));
        let totals = processes.measure(|_| {
            drop(live.take());
            Some(100)
        });
        assert_eq!(totals, (0, 0));
    }

    #[test]
    fn overlapping_navigation_cancellation_and_goodbye() {
        let ordinary = Processes::default();
        let private = ordinary.clone();
        let totals = || ordinary.measure(|pid| (pid != 2).then_some(100));
        let old = ordinary.start();
        old.0.set(1).unwrap();
        let next = ordinary.start();
        let worker = private.start();
        worker.0.set(2).unwrap();
        assert_eq!(totals(), (2, 100));
        next.0.set(3).unwrap();
        assert_eq!(totals(), (3, 200));
        drop(next);
        assert_eq!(totals(), (2, 100));
        drop(old);
        assert_eq!(totals(), (1, 0));
        drop(worker);
        assert_eq!(totals(), (0, 0));
    }
}
