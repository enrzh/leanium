//! Answers that a page process gets while they arrive (`lean_ipc::want::Want::stream`),
//! as the browser sees them. What was sent and not yet taken has a limit, so a page that
//! does not read makes the server wait and costs nothing here. The process says so, or
//! that it wants no more, to the thread that reads from it.

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use lean_ipc::want::{Flow, WINDOW};
use lean_net::CancelHandle;

/// Most that can be under way or wait for their turn. More are refused.
const MAX_FLOWS: usize = 4096;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One of them.
#[derive(Default)]
pub(super) struct OneFlow {
    /// Ends the request.
    pub cancel: CancelHandle,
    /// Bytes that were sent and not yet taken, and whether no more are wanted.
    state: Mutex<(usize, bool)>,
    room: Condvar,
}

impl OneFlow {
    /// Waits until so many bytes may be sent. `false` if none are wanted any more.
    pub fn wait_for(&self, bytes: usize) -> bool {
        let full = |state: &mut (usize, bool)| !state.1 && state.0 > 0 && state.0.saturating_add(bytes) > WINDOW;
        let mut state = self.room.wait_while(lock(&self.state), full).unwrap_or_else(PoisonError::into_inner);
        state.0 = state.0.saturating_add(bytes);
        !state.1
    }

    fn taken(&self, bytes: usize) {
        let mut state = lock(&self.state);
        state.0 = state.0.saturating_sub(bytes);
        drop(state);
        self.room.notify_all();
    }

    fn stop(&self) {
        lock(&self.state).1 = true;
        self.room.notify_all();
        self.cancel.cancel();
    }
}

/// Those of one process, by the number of the request; `None` once it is gone.
pub(super) struct Flows(Mutex<Option<HashMap<u64, Arc<OneFlow>>>>);

impl Default for Flows {
    fn default() -> Flows {
        Flows(Mutex::new(Some(HashMap::new())))
    }
}

impl Flows {
    /// The process wants something. If there are too many, there is no [`get`](Self::get)
    /// for it.
    pub fn begin(&self, number: u64) {
        if let Some(all) = lock(&self.0).as_mut() {
            // A number that is in use stays with its request.
            if all.len() < MAX_FLOWS {
                all.entry(number).or_default();
            }
        }
    }

    /// Takes in what the process says. Never waits.
    pub fn hear(&self, number: u64, word: Flow) {
        let Some(flow) = self.get(number) else { return };
        match word {
            Flow::Taken(bytes) => flow.taken(bytes as usize),
            Flow::Stop => flow.stop(),
        }
    }

    pub fn get(&self, number: u64) -> Option<Arc<OneFlow>> {
        lock(&self.0).as_ref()?.get(&number).cloned()
    }

    /// It is over.
    pub fn end(&self, number: u64) {
        if let Some(all) = lock(&self.0).as_mut() {
            all.remove(&number);
        }
    }

    /// Ends all, and there are no more.
    pub fn close(&self) {
        let all = lock(&self.0).take();
        all.into_iter().flatten().for_each(|(_, flow)| flow.stop());
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;

    #[test]
    fn no_more_is_sent_than_the_page_takes() {
        let flows = Flows::default();
        flows.begin(1);
        let flow = flows.get(1).unwrap();
        let (says, said) = mpsc::channel();
        let sender = std::thread::spawn(move || {
            for i in 0..5 {
                if !flow.wait_for(WINDOW / 2) {
                    return false;
                }
                says.send(i).unwrap();
            }
            true
        });
        let next = || said.recv_timeout(Duration::from_secs(10)).ok();
        let none = || assert!(said.recv_timeout(Duration::from_millis(50)).is_err());
        assert_eq!((next(), next()), (Some(0), Some(1)));
        none();
        // About another one, or nothing.
        flows.hear(2, Flow::Taken(u32::MAX));
        flows.hear(1, Flow::Taken(0));
        none();
        flows.hear(1, Flow::Taken(WINDOW as u32 / 2));
        assert_eq!(next(), Some(2));
        none();
        flows.hear(1, Flow::Stop);
        assert!(!sender.join().unwrap());
    }

    #[test]
    fn all_end_with_the_process() {
        let flows = Flows::default();
        flows.begin(1);
        let flow = flows.get(1).unwrap();
        assert!(flow.wait_for(WINDOW));
        let waits = flow.clone();
        let sender = std::thread::spawn(move || waits.wait_for(1));
        flows.close();
        assert!(!sender.join().unwrap() && flow.cancel.is_cancelled());
        flows.begin(2);
        assert!(flows.get(1).is_none() && flows.get(2).is_none());
    }

    #[test]
    fn there_are_only_so_many() {
        let flows = Flows::default();
        (0..=MAX_FLOWS as u64).for_each(|number| flows.begin(number));
        assert!(flows.get(0).is_some() && flows.get(MAX_FLOWS as u64).is_none());
        flows.end(0);
        flows.begin(MAX_FLOWS as u64);
        assert!(flows.get(MAX_FLOWS as u64).is_some());
    }
}
