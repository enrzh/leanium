//! Keeps the screen on.

use std::collections::BTreeSet;
use std::sync::{Mutex, PoisonError};

/// Who wants the screen to stay on, and what the system has given for all of them.
struct Held<T> {
    owners: BTreeSet<u64>,
    system: Option<T>,
}

impl<T> Held<T> {
    const fn new() -> Held<T> {
        Held { owners: BTreeSet::new(), system: None }
    }

    /// Asks the system for the first one, and gives back after the last one.
    fn turn(&mut self, owner: u64, on: bool, get: impl FnOnce() -> Option<T>, give_back: impl FnOnce(T)) -> bool {
        if on {
            if self.system.is_none() {
                self.system = get();
            }
            if self.system.is_some() {
                self.owners.insert(owner);
            }
            return self.system.is_some();
        }
        self.owners.remove(&owner);
        if self.owners.is_empty() {
            if let Some(system) = self.system.take() {
                give_back(system);
            }
        }
        true
    }
}

static HELD: Mutex<Held<u32>> = Mutex::new(Held::new());

/// From now on the screen does not go dark by itself, as `owner` wants it, or that does not want
/// it any more: it stays on until the last one says so. The system shows the reason to users who
/// look for it. False if that cannot be had.
pub fn keep_screen_on(owner: u64, on: bool) -> bool {
    HELD.lock().unwrap_or_else(PoisonError::into_inner).turn(owner, on, imp::get, imp::give_back)
}

#[cfg(target_os = "macos")]
mod imp {
    use objc2_core_foundation::CFString;

    #[link(name = "IOKit", kind = "framework")]
    extern "C" {
        fn IOPMAssertionCreateWithName(kind: *const CFString, level: u32, name: *const CFString, id: *mut u32) -> i32;
        fn IOPMAssertionRelease(id: u32) -> i32;
    }

    /// `kIOPMAssertionLevelOn`
    const ON: u32 = 255;

    pub fn get() -> Option<u32> {
        let kind = CFString::from_static_str("PreventUserIdleDisplaySleep");
        let name = CFString::from_static_str("A page in Leanium keeps the screen on");
        let mut id = 0;
        // SAFETY: both strings live during the call, which copies them, and `id` is a place
        // for a number.
        let failed = unsafe { IOPMAssertionCreateWithName(&*kind, ON, &*name, &mut id) };
        (failed == 0).then_some(id)
    }

    pub fn give_back(id: u32) {
        // SAFETY: the number comes from the call above and is given back once.
        unsafe { IOPMAssertionRelease(id) };
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    pub fn get() -> Option<u32> {
        None
    }

    pub fn give_back(_id: u32) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_one_turns_it_off() {
        let mut held = Held::new();
        let mut said = Vec::new();
        for (owner, on) in [(1, true), (2, true), (2, true), (1, false), (1, false), (2, false), (3, false), (3, true)] {
            let system = std::cell::RefCell::new(&mut said);
            let get = || {
                system.borrow_mut().push((owner, true));
                Some(())
            };
            assert!(held.turn(owner, on, get, |()| system.borrow_mut().push((owner, false))));
        }
        assert_eq!(said, [(1, true), (2, false), (3, true)]);
        // Who did not get it is not among them.
        let mut held = Held::<()>::new();
        assert!(!held.turn(1, true, || None, |()| ()) && held.owners.is_empty());
    }
}
