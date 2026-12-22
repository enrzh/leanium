use std::borrow::Borrow;
use std::cell::Cell;
use std::fmt;
use std::hash::{BuildHasher, Hash};

use hashbrown::{DefaultHashBuilder, HashTable};

struct Entry<K, V> {
    key: K,
    value: V,
    hash: u64,
    /// As charged, including [`BudgetedCache::OVERHEAD`].
    cost: usize,
    pins: u32,
    /// Read since the clock hand last passed.
    used: Cell<bool>,
}

/// Counters of a [`BudgetedCache`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheStats {
    /// Lookups that found an entry.
    pub hits: u64,
    /// Lookups that did not.
    pub misses: u64,
    /// Entries removed to stay inside the budget or by trimming.
    pub evictions: u64,
}

/// A map with a byte budget.
///
/// The caller states what a value costs; a fixed [`OVERHEAD`](Self::OVERHEAD)
/// per entry is added. Eviction uses the clock algorithm, which approximates
/// LRU: a read only sets a flag, so reads take `&self` and write one byte.
/// Entries live next to each other in one vector; a separate hash table holds
/// only 4-byte indices.
///
/// Pinned entries are never evicted. They count towards the budget, so the
/// cache can exceed it while too much is pinned.
///
/// The hasher is randomly seeded `foldhash`. The cache is `Send` but not
/// `Sync`; put it in a `Mutex` to share it.
pub struct BudgetedCache<K, V, S = DefaultHashBuilder> {
    index: HashTable<u32>,
    entries: Vec<Entry<K, V>>,
    hand: usize,
    bytes: usize,
    pinned_bytes: usize,
    budget: usize,
    hits: Cell<u64>,
    misses: Cell<u64>,
    evictions: u64,
    hasher: S,
}

impl<K: Hash + Eq, V> BudgetedCache<K, V> {
    /// An empty cache for `budget` bytes. Allocates nothing yet.
    pub fn new(budget: usize) -> Self {
        Self::with_hasher(budget, DefaultHashBuilder::default())
    }
}

impl<K: Hash + Eq, V, S: BuildHasher> BudgetedCache<K, V, S> {
    /// Bytes charged per entry on top of the stated cost: the record itself
    /// and its share of the hash table.
    pub const OVERHEAD: usize = size_of::<Entry<K, V>>() + 8;

    /// Like [`new`](BudgetedCache::new) with another hasher.
    pub fn with_hasher(budget: usize, hasher: S) -> Self {
        BudgetedCache {
            index: HashTable::new(),
            entries: Vec::new(),
            hand: 0,
            bytes: 0,
            pinned_bytes: 0,
            budget,
            hits: Cell::new(0),
            misses: Cell::new(0),
            evictions: 0,
            hasher,
        }
    }

    #[inline]
    fn find<Q: Hash + Eq + ?Sized>(&self, key: &Q) -> Option<usize>
    where
        K: Borrow<Q>,
    {
        self.find_hashed(self.hasher.hash_one(key), key)
    }

    #[inline]
    fn find_hashed<Q: Eq + ?Sized>(&self, hash: u64, key: &Q) -> Option<usize>
    where
        K: Borrow<Q>,
    {
        self.index
            .find(hash, |&i| self.entries[i as usize].key.borrow() == key)
            .map(|&i| i as usize)
    }

    /// Looks up a value and marks it as recently used.
    #[inline]
    pub fn get<Q: Hash + Eq + ?Sized>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
    {
        let Some(i) = self.find(key) else {
            self.misses.set(self.misses.get() + 1);
            return None;
        };
        self.hits.set(self.hits.get() + 1);
        let e = &self.entries[i];
        e.used.set(true);
        Some(&e.value)
    }

    /// Like [`get`](Self::get), for changing the value in place. If that
    /// changes its size, call [`set_cost`](Self::set_cost).
    pub fn get_mut<Q: Hash + Eq + ?Sized>(&mut self, key: &Q) -> Option<&mut V>
    where
        K: Borrow<Q>,
    {
        let Some(i) = self.find(key) else {
            self.misses.set(self.misses.get() + 1);
            return None;
        };
        self.hits.set(self.hits.get() + 1);
        let e = &mut self.entries[i];
        e.used.set(true);
        Some(&mut e.value)
    }

    /// Whether the key is present. Does not count as a use.
    pub fn contains<Q: Hash + Eq + ?Sized>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
    {
        self.find(key).is_some()
    }

    /// Stores a value whose memory is `cost` bytes, evicting others as needed.
    /// An existing entry for the key is replaced and keeps its pins.
    ///
    /// Gives the value back if it cannot fit next to the pinned entries; the
    /// old value for the key is gone in that case too, because it is stale.
    /// Use [`insert_pinned`](Self::insert_pinned) for values that must stay.
    pub fn insert(&mut self, key: K, value: V, cost: usize) -> Result<(), V> {
        let charge = cost.saturating_add(Self::OVERHEAD);
        let hash = self.hasher.hash_one(&key);
        if let Some(i) = self.find_hashed(hash, &key) {
            if self.entries[i].pins == 0 && self.pinned_bytes.saturating_add(charge) > self.budget {
                self.take(i);
                return Err(value);
            }
            self.entries[i].value = value;
            self.charge(i, charge);
            self.entries[i].used.set(true);
            self.shrink_below(self.budget, Some(i));
            return Ok(());
        }
        if self.pinned_bytes.saturating_add(charge) > self.budget {
            return Err(value);
        }
        self.add(key, hash, value, charge, 0);
        Ok(())
    }

    /// Stores a value and pins it once. Always succeeds, even over budget.
    pub fn insert_pinned(&mut self, key: K, value: V, cost: usize) {
        let charge = cost.saturating_add(Self::OVERHEAD);
        let hash = self.hasher.hash_one(&key);
        match self.find_hashed(hash, &key) {
            Some(i) => {
                self.pin_at(i);
                self.entries[i].value = value;
                self.charge(i, charge);
                self.shrink_below(self.budget, None);
            }
            None => self.add(key, hash, value, charge, 1),
        }
    }

    fn add(&mut self, key: K, hash: u64, value: V, charge: usize, pins: u32) {
        let evicted = self.shrink_below(self.budget.saturating_sub(charge), None);
        let i = self.entries.len();
        // Indices are 32 bits wide, and the top one is reserved for `swap`.
        // That many entries would take hundreds of gigabytes.
        if i >= u32::MAX as usize {
            return;
        }
        let entries = &self.entries;
        self.index
            .insert_unique(hash, i as u32, |&j| entries[j as usize].hash);
        self.entries.push(Entry {
            key,
            value,
            hash,
            cost: charge,
            pins,
            used: Cell::new(false),
        });
        self.bytes += charge;
        if pins > 0 {
            self.pinned_bytes += charge;
        }
        // The new entry takes the place of the last victim, right behind the
        // hand, so that the hand reaches it last. The entry that `take` had
        // moved there goes back to the end.
        if evicted {
            let slot = self.hand - 1;
            if slot < i {
                self.swap(slot, i);
            }
        }
    }

    fn swap(&mut self, a: usize, b: usize) {
        let (ha, hb) = (self.entries[a].hash, self.entries[b].hash);
        // Mark first: both indices may sit in one probe sequence.
        if let Some(s) = self.index.find_mut(ha, |&i| i == a as u32) {
            *s = u32::MAX;
        }
        if let Some(s) = self.index.find_mut(hb, |&i| i == b as u32) {
            *s = a as u32;
        }
        if let Some(s) = self.index.find_mut(ha, |&i| i == u32::MAX) {
            *s = b as u32;
        }
        self.entries.swap(a, b);
    }

    fn charge(&mut self, i: usize, charge: usize) {
        let e = &mut self.entries[i];
        self.bytes = self.bytes - e.cost + charge;
        if e.pins > 0 {
            self.pinned_bytes = self.pinned_bytes - e.cost + charge;
        }
        e.cost = charge;
    }

    /// Corrects the cost of an entry whose value changed size, and evicts if
    /// that put the cache over budget.
    pub fn set_cost<Q: Hash + Eq + ?Sized>(&mut self, key: &Q, cost: usize)
    where
        K: Borrow<Q>,
    {
        if let Some(i) = self.find(key) {
            self.charge(i, cost.saturating_add(Self::OVERHEAD));
            self.shrink_below(self.budget, None);
        }
    }

    /// Removes an entry, pinned or not.
    pub fn remove<Q: Hash + Eq + ?Sized>(&mut self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
    {
        let i = self.find(key)?;
        Some(self.take(i))
    }

    /// Takes entry `i` out; the last entry moves into its place.
    fn take(&mut self, i: usize) -> V {
        if let Ok(slot) = self
            .index
            .find_entry(self.entries[i].hash, |&j| j == i as u32)
        {
            slot.remove();
        }
        let last = self.entries.len() - 1;
        if i != last {
            let hash = self.entries[last].hash;
            if let Some(slot) = self.index.find_mut(hash, |&j| j == last as u32) {
                *slot = i as u32;
            }
        }
        let e = self.entries.swap_remove(i);
        self.bytes -= e.cost;
        if e.pins > 0 {
            self.pinned_bytes -= e.cost;
        }
        e.value
    }

    /// Evicts unpinned entries, except `keep`, until at most `target` bytes
    /// are held. If that evicted anything, the last victim was at `hand - 1`.
    fn shrink_below(&mut self, target: usize, mut keep: Option<usize>) -> bool {
        let mut evicted = false;
        // Entries passed since the last change; a full round means that
        // nothing is left to evict.
        let mut idle = 0;
        while self.bytes > target && self.bytes > self.pinned_bytes && idle <= self.entries.len() {
            if self.hand >= self.entries.len() {
                self.hand = 0;
            }
            let at = self.hand;
            self.hand += 1;
            let e = &self.entries[at];
            if e.pins > 0 || keep == Some(at) {
                idle += 1;
                continue;
            }
            idle = 0;
            if e.used.replace(false) {
                continue;
            }
            if keep == Some(self.entries.len() - 1) {
                keep = Some(at);
            }
            // The entry that moves to `at` is not looked at in this round. It
            // may be the newest one.
            self.take(at);
            self.evictions += 1;
            evicted = true;
        }
        evicted
    }

    fn pin_at(&mut self, i: usize) {
        let e = &mut self.entries[i];
        if e.pins == 0 {
            self.pinned_bytes += e.cost;
        }
        e.pins = e.pins.saturating_add(1);
    }

    /// Protects an entry from eviction until [`unpin`](Self::unpin) has been
    /// called as often. False if the key is absent.
    pub fn pin<Q: Hash + Eq + ?Sized>(&mut self, key: &Q) -> bool
    where
        K: Borrow<Q>,
    {
        let found = self.find(key);
        if let Some(i) = found {
            self.pin_at(i);
        }
        found.is_some()
    }

    /// Takes back one [`pin`](Self::pin). Evicts if the cache is over budget.
    pub fn unpin<Q: Hash + Eq + ?Sized>(&mut self, key: &Q)
    where
        K: Borrow<Q>,
    {
        let Some(i) = self.find(key) else { return };
        let e = &mut self.entries[i];
        if e.pins == 0 {
            return;
        }
        e.pins -= 1;
        if e.pins == 0 {
            self.pinned_bytes -= e.cost;
            self.shrink_below(self.budget, None);
        }
    }

    /// Evicts down to `bytes`, least recently used first, and gives spare table
    /// memory back. The budget stays. Returns the bytes freed.
    pub fn trim_to(&mut self, bytes: usize) -> usize {
        let before = self.bytes;
        self.shrink_below(bytes, None);
        if self.entries.len() <= self.entries.capacity() / 2 {
            self.entries.shrink_to_fit();
            let entries = &self.entries;
            self.index.shrink_to_fit(|&j| entries[j as usize].hash);
        }
        before - self.bytes
    }

    /// Drops everything that is not pinned. Returns the bytes freed.
    pub fn purge(&mut self) -> usize {
        self.trim_to(0)
    }

    /// Changes the budget and evicts down to it.
    pub fn set_budget(&mut self, budget: usize) {
        self.budget = budget;
        self.shrink_below(budget, None);
    }

    /// The budget in bytes.
    pub fn budget(&self) -> usize {
        self.budget
    }

    /// Bytes held, including the overhead per entry.
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// The part of [`bytes`](Self::bytes) that is pinned.
    pub fn pinned_bytes(&self) -> usize {
        self.pinned_bytes
    }

    /// Number of entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether there are no entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Hits, misses and evictions so far.
    pub fn stats(&self) -> CacheStats {
        CacheStats {
            hits: self.hits.get(),
            misses: self.misses.get(),
            evictions: self.evictions,
        }
    }

    /// All entries, in no particular order. Does not count as a use.
    pub fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
        self.entries.iter().map(|e| (&e.key, &e.value))
    }
}

impl<K, V, S> fmt::Debug for BudgetedCache<K, V, S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BudgetedCache")
            .field("entries", &self.entries.len())
            .field("bytes", &self.bytes)
            .field("pinned_bytes", &self.pinned_bytes)
            .field("budget", &self.budget)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    type Cache = BudgetedCache<u32, u32>;
    const E: usize = Cache::OVERHEAD;

    /// Recomputes everything the cache keeps incrementally.
    fn check(c: &Cache) {
        assert_eq!(c.index.len(), c.entries.len());
        for (i, e) in c.entries.iter().enumerate() {
            assert_eq!(c.find(&e.key), Some(i));
        }
        let sum = |pinned: bool| -> usize {
            let picked = c.entries.iter().filter(|e| !pinned || e.pins > 0);
            picked.map(|e| e.cost).sum()
        };
        assert_eq!((c.bytes, c.pinned_bytes), (sum(false), sum(true)));
    }

    #[test]
    fn evicts_what_was_not_used() {
        let mut c = Cache::new(4 * (E + 100));
        for k in 0..4 {
            c.insert(k, k, 100).unwrap();
        }
        assert_eq!(c.get(&0), Some(&0));
        c.insert(4, 4, 100).unwrap();
        assert!(c.contains(&0) && !c.contains(&1) && c.contains(&4));
        c.insert(5, 5, 100).unwrap();
        assert!(c.contains(&4) && !c.contains(&2));
        assert_eq!(c.get(&9), None);
        assert_eq!(
            c.stats(),
            CacheStats {
                hits: 1,
                misses: 1,
                evictions: 2
            }
        );
        check(&c);
    }

    #[test]
    fn pinned_entries_stay() {
        let mut c = Cache::new(2 * (E + 100));
        c.insert_pinned(1, 1, 500);
        assert!(c.bytes() > c.budget());
        assert_eq!(c.insert(2, 2, 0), Err(2));
        assert!(c.pin(&1));
        c.unpin(&1);
        assert_eq!(c.purge(), 0);
        assert!(c.contains(&1));
        c.unpin(&1);
        assert!(c.is_empty() && c.bytes() == 0 && c.pinned_bytes() == 0);
        assert!(!c.pin(&1));
    }

    #[test]
    fn oversized_and_stale_values() {
        let mut c = Cache::new(E + 100);
        c.insert(1, 1, 100).unwrap();
        assert_eq!(c.insert(2, 2, 101), Err(2));
        assert!(c.contains(&1));
        assert_eq!(c.insert(1, 9, 101), Err(9));
        assert!(!c.contains(&1));
        c.insert(1, 1, 10).unwrap();
        c.set_cost(&1, 1000);
        assert!(c.is_empty());
        check(&c);
    }

    #[test]
    fn random_operations_keep_the_books() {
        let mut c = Cache::new(60 * (E + 50));
        let mut pins: HashMap<u32, u32> = HashMap::new();
        let mut x = 12345u32;
        for step in 0..60_000 {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            let (k, cost) = ((x >> 8) % 200, (x >> 20) as usize % 120);
            match x % 16 {
                0..=5 => {
                    let _ = c.get(&k);
                }
                6..=11 => {
                    let kept = pins.contains_key(&k);
                    let stored = c.insert(k, k, cost).is_ok();
                    assert!(stored || !kept);
                }
                12 if pins.len() < 20 => {
                    if c.pin(&k) {
                        *pins.entry(k).or_default() += 1;
                    }
                }
                13 => {
                    if let Some(&k) = pins.keys().next() {
                        c.unpin(&k);
                        let n = pins.get_mut(&k).unwrap();
                        *n -= 1;
                        if *n == 0 {
                            pins.remove(&k);
                        }
                    }
                }
                14 => {
                    c.remove(&k);
                    pins.remove(&k);
                }
                15 if step % 50 == 0 => {
                    c.trim_to(cost * 50);
                }
                _ => c.set_cost(&k, cost),
            }
            assert!(c.bytes <= c.budget.max(c.pinned_bytes));
            assert!(pins.keys().all(|k| c.contains(k)));
            if step % 97 == 0 {
                check(&c);
            }
        }
    }

    #[test]
    fn hit_rate_is_close_to_lru() {
        // A skewed trace over 20000 keys against a cache of 2000 entries.
        let mut c: BudgetedCache<u32, ()> = BudgetedCache::new(0);
        c.set_budget(2000 * BudgetedCache::<u32, ()>::OVERHEAD);
        let mut stamp: HashMap<u32, u64> = HashMap::new();
        let mut order = std::collections::BTreeMap::new();
        let (mut hits, mut x) = (0u64, 1u64);
        for t in 0..300_000u64 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let u = (x >> 11) as f64 / (1u64 << 53) as f64;
            let k = 20_000f64.powf(u) as u32;
            if c.get(&k).is_none() {
                c.insert(k, (), 0).unwrap();
            }
            match stamp.insert(k, t) {
                Some(old) => {
                    hits += 1;
                    order.remove(&old);
                }
                None if stamp.len() > 2000 => {
                    let (_, victim) = order.pop_first().unwrap();
                    stamp.remove(&victim);
                }
                None => {}
            }
            order.insert(t, k);
        }
        let (clock, lru) = (c.stats().hits as f64, hits as f64);
        assert!(clock > lru * 0.98, "clock {clock}, LRU {lru}");
    }
}
