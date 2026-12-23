//! Who holds how much memory, by tab and by kind.
//!
//! Counting is one relaxed atomic addition per level (process, tab), so owners
//! of bulk data report when their size changes, not per allocation. The usual
//! form is a [`Charge`] beside the data: `charge.set(doc.memory_usage().total())`
//! after a load, a layout or a freeze; it takes itself back when it is dropped.

use std::cell::RefCell;
use std::fmt;
use std::sync::atomic::{AtomicI64, Ordering::Relaxed};
use std::sync::Arc;

/// What memory is used for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum MemoryKind {
    /// Documents.
    Dom,
    /// Style sheets and computed styles.
    Style,
    /// Box trees, lines, shaped text.
    Layout,
    /// Recorded drawing commands.
    DisplayList,
    /// Raster tiles and pictures of tabs.
    Tiles,
    /// Images, encoded and decoded, and canvases.
    Images,
    /// Script heaps, sources and code.
    Script,
    /// Packed state of tabs that are not used.
    Frozen,
    /// Fonts and glyphs.
    Fonts,
    /// Responses and buffers of the network layer.
    Network,
    /// Everything else that is worth counting.
    Other,
}

const KINDS: usize = 11;

impl MemoryKind {
    /// All kinds, in the order of their declaration.
    pub const ALL: [MemoryKind; KINDS] = [
        MemoryKind::Dom,
        MemoryKind::Style,
        MemoryKind::Layout,
        MemoryKind::DisplayList,
        MemoryKind::Tiles,
        MemoryKind::Images,
        MemoryKind::Script,
        MemoryKind::Frozen,
        MemoryKind::Fonts,
        MemoryKind::Network,
        MemoryKind::Other,
    ];

    /// A short name for statistics.
    pub fn name(self) -> &'static str {
        match self {
            MemoryKind::Dom => "dom",
            MemoryKind::Style => "style",
            MemoryKind::Layout => "layout",
            MemoryKind::DisplayList => "display_list",
            MemoryKind::Tiles => "tiles",
            MemoryKind::Images => "images",
            MemoryKind::Script => "script",
            MemoryKind::Frozen => "frozen",
            MemoryKind::Fonts => "fonts",
            MemoryKind::Network => "network",
            MemoryKind::Other => "other",
        }
    }
}

struct Counters([AtomicI64; KINDS]);

impl Counters {
    const fn new() -> Self {
        Counters([const { AtomicI64::new(0) }; KINDS])
    }

    fn add(&self, kind: MemoryKind, delta: i64) {
        self.0[kind as usize].fetch_add(delta, Relaxed);
    }

    fn usage(&self) -> MemoryUsage {
        MemoryUsage(std::array::from_fn(|i| self.0[i].load(Relaxed).max(0) as u64))
    }
}

static PROCESS: Counters = Counters::new();

thread_local! {
    static CURRENT: RefCell<Option<MemoryAccount>> = const { RefCell::new(None) };
}

/// Bytes by kind at one moment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemoryUsage([u64; KINDS]);

impl MemoryUsage {
    /// Bytes of one kind.
    pub fn get(&self, kind: MemoryKind) -> u64 {
        self.0[kind as usize]
    }

    /// Bytes of all kinds.
    pub fn total(&self) -> u64 {
        self.0.iter().sum()
    }

    /// The kinds that hold something, largest first.
    pub fn largest(&self) -> Vec<(MemoryKind, u64)> {
        let mut all: Vec<_> = MemoryKind::ALL.into_iter().map(|k| (k, self.get(k))).collect();
        all.retain(|k| k.1 > 0);
        all.sort_by_key(|k| std::cmp::Reverse(k.1));
        all
    }
}

/// The memory of one tab (or of any other owner). Clones share the numbers and
/// may be used from any thread. Everything counted here also counts for the
/// process, see [`memory_by_kind`].
#[derive(Clone)]
pub struct MemoryAccount(Arc<Counters>);

impl MemoryAccount {
    /// An account with nothing in it.
    pub fn new() -> Self {
        MemoryAccount(Arc::new(Counters::new()))
    }

    /// Adds `delta` bytes, or takes them away.
    pub fn add(&self, kind: MemoryKind, delta: isize) {
        self.0.add(kind, delta as i64);
        PROCESS.add(kind, delta as i64);
    }

    /// What it holds now.
    pub fn usage(&self) -> MemoryUsage {
        self.0.usage()
    }

    /// Makes this the account of the current thread, for [`account`] and
    /// [`Charge::new`], until the result is dropped. A page thread does this
    /// once at its start.
    pub fn enter(&self) -> EnteredAccount {
        EnteredAccount {
            before: CURRENT.replace(Some(self.clone())),
            _here: std::marker::PhantomData,
        }
    }
}

impl Default for MemoryAccount {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for MemoryAccount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.usage().largest()).finish()
    }
}

/// Restores the account that the thread had before. See [`MemoryAccount::enter`].
#[must_use = "the account is left again when this is dropped"]
pub struct EnteredAccount {
    before: Option<MemoryAccount>,
    /// It belongs to this thread.
    _here: std::marker::PhantomData<*const ()>,
}

impl Drop for EnteredAccount {
    fn drop(&mut self) {
        CURRENT.set(self.before.take());
    }
}

/// Counts `delta` bytes more (or fewer) of `kind` for the process and for the
/// account of this thread, if it has one. What is added on one thread and
/// taken away on another ends up in the wrong account; use a [`Charge`] there.
pub fn account(kind: MemoryKind, delta: isize) {
    PROCESS.add(kind, delta as i64);
    CURRENT.with_borrow(|current| {
        if let Some(MemoryAccount(tab)) = current {
            tab.add(kind, delta as i64);
        }
    });
}

/// What has been counted for the whole process.
pub fn memory_by_kind() -> MemoryUsage {
    PROCESS.usage()
}

/// The bytes of one owner. Keep it beside the data; dropping it takes them
/// back from the account it was made with, on whichever thread that happens.
#[derive(Debug)]
pub struct Charge {
    account: Option<MemoryAccount>,
    kind: MemoryKind,
    bytes: usize,
}

impl Charge {
    /// Nothing yet, for the account of the current thread.
    pub fn new(kind: MemoryKind) -> Self {
        Charge {
            account: CURRENT.with_borrow(Clone::clone),
            kind,
            bytes: 0,
        }
    }

    /// Nothing yet, for `account`.
    pub fn to(account: &MemoryAccount, kind: MemoryKind) -> Self {
        Charge {
            account: Some(account.clone()),
            kind,
            bytes: 0,
        }
    }

    /// The owner holds `bytes` now.
    pub fn set(&mut self, bytes: usize) {
        let delta = bytes as i64 - self.bytes as i64;
        if delta != 0 {
            PROCESS.add(self.kind, delta);
            if let Some(MemoryAccount(tab)) = &self.account {
                tab.add(self.kind, delta);
            }
            self.bytes = bytes;
        }
    }

    /// What was [`set`](Self::set) last.
    pub fn bytes(&self) -> usize {
        self.bytes
    }
}

impl Drop for Charge {
    fn drop(&mut self) {
        self.set(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The tests of this file run at the same time in one process, so each one
    // looks at kinds of its own in the numbers of the process.

    #[test]
    fn tabs_are_counted_apart_and_together() {
        let (a, b) = (MemoryAccount::new(), MemoryAccount::new());
        let mut dom = Charge::to(&a, MemoryKind::Dom);
        dom.set(1000);
        let mut tiles = {
            let _in = b.enter();
            account(MemoryKind::Tiles, 50);
            {
                let _in = a.enter();
                account(MemoryKind::Tiles, 7);
            }
            Charge::new(MemoryKind::Tiles)
        };
        tiles.set(500);
        account(MemoryKind::Tiles, 1);
        assert_eq!(a.usage().largest(), [(MemoryKind::Dom, 1000), (MemoryKind::Tiles, 7)]);
        assert_eq!(b.usage().largest(), [(MemoryKind::Tiles, 550)]);
        assert_eq!(memory_by_kind().get(MemoryKind::Tiles), 558);
        assert_eq!(memory_by_kind().get(MemoryKind::Dom), 1000);
        dom.set(400);
        assert_eq!((a.usage().total(), dom.bytes()), (407, 400));
        std::thread::spawn(move || drop((dom, tiles))).join().unwrap();
        assert_eq!((a.usage().total(), b.usage().total()), (7, 50));
    }

    #[test]
    fn too_much_taken_away_shows_as_nothing() {
        let a = MemoryAccount::new();
        a.add(MemoryKind::Other, -5);
        assert_eq!(a.usage().total(), 0);
        a.add(MemoryKind::Other, 6);
        assert_eq!(a.usage().total(), 1);
    }

    #[test]
    fn kinds_are_listed_in_order() {
        for (i, kind) in MemoryKind::ALL.into_iter().enumerate() {
            assert_eq!(kind as usize, i);
        }
    }
}
