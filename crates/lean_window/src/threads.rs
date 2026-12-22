//! Threads that run pages, one page at a time.
//!
//! A [`FontContext`] indexes the system fonts, which takes about 20 ms, and it
//! cannot move to another thread. A thread whose page has ended therefore
//! waits a while for the next one and keeps its context: following a link
//! alternates between two threads and builds no new index.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use lean_paint::FontContext;

/// The font context of a thread; created when first needed.
pub type Fonts = Option<FontContext>;

type Job = Box<dyn FnOnce(&mut Fonts) + Send>;

/// How long a thread waits for another page.
const PATIENCE: Duration = Duration::from_secs(10);
/// Threads that wait at the same time.
const MAX_IDLE: usize = 1;

/// Waiting threads: an id and where to send the next job.
type Idle = Mutex<Vec<(u64, Sender<Job>)>>;

/// Starts jobs on waiting threads, or on new ones.
#[derive(Default)]
pub struct Threads {
    idle: Arc<Idle>,
}

fn lock(idle: &Idle) -> MutexGuard<'_, Vec<(u64, Sender<Job>)>> {
    idle.lock().unwrap_or_else(|e| e.into_inner())
}

impl Threads {
    /// Runs a job on a thread of its own. Fails if none can be created.
    pub fn run(&self, job: impl FnOnce(&mut Fonts) + Send + 'static) -> std::io::Result<()> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let mut job: Job = Box::new(job);
        let waiting = lock(&self.idle).pop();
        if let Some((_, thread)) = waiting {
            match thread.send(job) {
                Ok(()) => return Ok(()),
                Err(e) => job = e.0,
            }
        }
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let idle = self.idle.clone();
        let serve = move || {
            let (sender, jobs) = channel::<Job>();
            let mut fonts = None;
            job(&mut fonts);
            loop {
                {
                    let mut idle = lock(&idle);
                    if fonts.is_none() || idle.len() >= MAX_IDLE {
                        return;
                    }
                    idle.push((id, sender.clone()));
                }
                let next = match jobs.recv_timeout(PATIENCE) {
                    Ok(job) => job,
                    Err(RecvTimeoutError::Disconnected) => return,
                    Err(RecvTimeoutError::Timeout) => {
                        let mut idle = lock(&idle);
                        match idle.iter().position(|(i, _)| *i == id) {
                            Some(i) => {
                                idle.remove(i);
                                return;
                            }
                            // Taken from the list just now: a job is on its way.
                            None => {
                                drop(idle);
                                match jobs.recv_timeout(PATIENCE) {
                                    Ok(job) => job,
                                    Err(_) => return,
                                }
                            }
                        }
                    }
                };
                next(&mut fonts);
            }
        };
        std::thread::Builder::new()
            .name("page".into())
            .stack_size(8 << 20)
            .spawn(serve)
            .map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_waiting_thread_keeps_its_fonts() {
        let threads = Threads::default();
        let (tx, rx) = channel();
        for _ in 0..3 {
            let tx = tx.clone();
            let job = move |fonts: &mut Fonts| {
                let had = fonts.is_some();
                fonts.get_or_insert_with(FontContext::new);
                let _ = tx.send((had, std::thread::current().id()));
            };
            threads.run(job).unwrap();
            // Until the thread waits for work.
            while lock(&threads.idle).is_empty() {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        let got: Vec<_> = rx.try_iter().collect();
        assert_eq!(
            got.iter().map(|g| g.0).collect::<Vec<_>>(),
            [false, true, true]
        );
        assert!(got.iter().all(|g| g.1 == got[0].1));
    }
}
