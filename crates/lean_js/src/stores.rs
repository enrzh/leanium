//! What V8 takes straight from the system for a page, past the allocator of
//! array buffers: the memories of WebAssembly and buffers that can grow. V8
//! reserves addresses for all that such a one may ever be, and then makes them
//! usable from the start on, as far as it has grown. That much counts for the
//! page, along with its array buffers.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::ffi::BufferBudget;

/// The addresses of one begin at a multiple of this at most. Those of heaps
/// are aligned to more.
const ALIGNMENT: usize = 64 << 10;

struct Store {
    /// Usable bytes from its start on.
    used: usize,
    budget: Arc<BufferBudget>,
}

/// By address.
static STORES: Mutex<BTreeMap<usize, Store>> = Mutex::new(BTreeMap::new());

fn stores() -> MutexGuard<'static, BTreeMap<usize, Store>> {
    STORES.lock().unwrap_or_else(PoisonError::into_inner)
}

thread_local! {
    /// That of the page whose isolate is entered. Threads of V8 have none.
    static CURRENT: RefCell<Option<Arc<BufferBudget>>> = const { RefCell::new(None) };
    /// What the reservation that is being made is aligned to.
    static ALIGNED: Cell<usize> = const { Cell::new(usize::MAX) };
}

/// Another page runs on this thread, or none. Returns the one before.
pub(crate) fn enter(budget: Option<Arc<BufferBudget>>) -> Option<Arc<BufferBudget>> {
    CURRENT.try_with(|c| c.replace(budget)).ok().flatten()
}

/// V8 is about to take addresses, which [`reserved`] will tell.
pub(crate) fn reserving(alignment: usize) {
    ALIGNED.set(alignment);
}

/// V8 has got addresses that cannot be used yet.
pub(crate) fn reserved(at: usize) {
    if at == 0 || ALIGNED.get() > ALIGNMENT {
        return;
    }
    let current = CURRENT.try_with(|c| c.borrow().clone()).ok().flatten();
    if let Some(budget) = current {
        // Others may be among them, such as further stacks for WebAssembly. V8
        // never makes those usable from their first byte on.
        stores().insert(at, Store { used: 0, budget });
    }
}

/// V8 wants to use `length` bytes. `false` if the page may not have that many,
/// which script sees as an exception. Whatever is not of this kind passes, as
/// V8 would end the process.
pub(crate) fn commit(at: usize, length: usize) -> bool {
    let mut stores = stores();
    let Some(store) = stores.get_mut(&at) else {
        return true;
    };
    let more = length.saturating_sub(store.used);
    if more > 0 && !store.budget.take(more) {
        return false;
    }
    store.used += more;
    true
}

/// V8 has no more use for the bytes from `at` on.
pub(crate) fn decommit(at: usize) {
    let mut stores = stores();
    let Some((start, store)) = stores.range_mut(..=at).next_back() else {
        return;
    };
    let left = at - start;
    if left < store.used {
        store.budget.give_back(store.used - left);
        store.used = left;
    }
}

/// The addresses are given back.
pub(crate) fn freed(at: usize) {
    let store = stores().remove(&at);
    if let Some(store) = store {
        store.budget.give_back(store.used);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_what_is_usable() {
        // No real addresses, so nothing else has these.
        const AT: usize = 1 << 20;
        let budget = BufferBudget::new(1000, Arc::default());
        let before = enter(Some(budget.clone()));
        reserving(ALIGNMENT);
        reserved(AT);
        reserving(256 << 10);
        reserved(AT + 5000);
        enter(before);
        assert!(commit(AT, 600) && commit(AT, 900) && !commit(AT, 1100));
        // Not from the start, or not one of these.
        assert!(commit(AT + 100, 9999) && commit(AT + 5000, 9999));
        decommit(AT + 300);
        assert!(budget.take(700) && !budget.take(1));
        budget.give_back(700);
        freed(AT);
        assert!(budget.take(1000) && commit(AT, 9999));
    }
}
