//! The disk tier of the HTTP cache.
//!
//! # Layout
//!
//! `cache/<xx>/<hash>.e` holds one entry each (`xx` is the top byte of the hash, so no
//! directory holds more than a few hundred files); `cache/index` is a compact snapshot of
//! what the entries are; `cache/dirty` exists while a process has the cache open.
//!
//! An entry file is self-describing:
//!
//! ```text
//! "LNE1" | head_len u32 | CRC-32 of head u32 | head | body
//! head = partition?, url, final url, mime, charset?, status, address space, codec, expires,
//!        stored-at, raw length, stored length, CRC-32 of body, headers, vary (names + hashes)
//! ```
//!
//! The file is valid only if its length is exactly `12 + head_len + stored_len` and both
//! checksums match. A reader checks that (a CRC-32 runs at several GB/s) on every hit, so a torn
//! or flipped file is dropped and never yields a wrong body. Entry files are written to a
//! temporary name and renamed, without fsync: the cache can be rebuilt from the network, and
//! the checksums find what a power failure left behind.
//!
//! The index lives in memory as one 40-byte record per entry (hash, last use, size, expiry,
//! partition and site ids). On disk it is a snapshot (`cache/index`, written atomically) plus a
//! journal (`cache/journal`): after the snapshot every change to the set of entries (an insert with
//! its record, a removal) is appended as one checksummed record per write, about 100 bytes per
//! entry, so a flush costs what changed and not the size of the cache (measured: a 520 KB snapshot
//! of 14,000 entries rewritten at every exit before). Uses of an entry (the LRU order) are not
//! journaled; they reach the disk with the next snapshot (when the journal has grown past half the
//! snapshot, every five minutes if only the order changed, and at exit for small indexes). The
//! journal names the clock of the snapshot it follows, so one left over from before a newer
//! snapshot is recognised and ignored. Replay stops at the first record that fails its length or
//! checksum; the entry files are then looked at, as after a crash. With a profile key every record
//! is sealed.
//! If the snapshot is missing or damaged, the journal is damaged, or the process did not close
//! cleanly (`dirty` exists), the entry files are scanned: heads only, never bodies.
//!
//! # Keys and privacy
//!
//! The key is the request's `cache_partition` (the top-level site chosen by the embedder, the
//! double key) plus the URL; method is always GET. The file name is a salted hash of the key
//! (the salt is per profile); the full key is inside the file and compared on every read, so a
//! collision is a miss. `Vary` values are stored only as salted hashes: a `Vary: Cookie`
//! entry does not put the cookie header on disk. URLs, headers and bodies are stored in the
//! clear and are readable by the profile's user (and by anyone with the disk).

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use lean_mem::{decompress, Codec, Compressor, PageVec};
use url::Url;

use super::bin::{hash64, seal, unseal, Rd, Wr};
use super::fsutil::{atomic_write_mkdir, atomic_write_parts_mkdir, create_private_dir, open_private_rw, read_capped_pages, TMP_PREFIX};
use crate::body::Stored;
use crate::cache::Validators;
use crate::{registrable_domain, AddressSpace, Response};

const ENTRY_MAGIC: &[u8; 4] = b"LNE1";
const INDEX_MAGIC: &[u8; 4] = b"LNCI";
const INDEX_VERSION: u32 = 1;
const PREFIX: usize = 12;
/// Largest head accepted (a head is a few hundred bytes to a few KB).
const MAX_HEAD: usize = 1 << 20;
/// What one string in a head may be.
const MAX_STR: usize = 64 * 1024;
/// Never allocate more than this for one decoded body, whatever a file claims.
const HARD_MAX_RAW: usize = 256 << 20;
/// Disk block size used to account for space (small files occupy a whole block).
const BLOCK: u64 = 4096;
const INDEX_FILE_MAX: u64 = 256 << 20;
/// Room for the head around a body when reading an entry file.
const READ_SLACK: u64 = 4 << 20;
/// Longest freshness taken from a file: one year (as `cache::MAX_FRESH`).
const MAX_FRESH_SECS: u64 = 31_536_000;

/// Size on disk of a file of `len` bytes.
fn alloc(len: u64) -> u64 {
    len.div_ceil(BLOCK) * BLOCK
}

/// Registrable domain of a URL's host, else the host.
pub(crate) fn site_of_url(url: &str) -> String {
    match Url::parse(url).ok().and_then(|u| u.host_str().map(str::to_ascii_lowercase)) {
        Some(h) => registrable_domain(&h).map_or(h.clone(), str::to_string),
        None => String::new(),
    }
}

/// The site of a partition key or of a site argument: the part before the first `|` (the
/// embedder may append more), read as a URL or a host name, reduced to its registrable domain.
pub(crate) fn site_of_key(key: &str) -> String {
    let k = key.split('|').next().unwrap_or("").trim();
    let host = match Url::parse(k).ok().and_then(|u| u.host_str().map(str::to_ascii_lowercase)) {
        Some(h) => h,
        None => k.trim_matches('.').to_ascii_lowercase(),
    };
    registrable_domain(&host).map_or(host.clone(), str::to_string)
}

/// A response to store.
pub(crate) struct StoreJob {
    pub partition: Option<String>,
    pub url: String,
    pub response: Stored,
    pub fresh_for: Duration,
    /// `Vary` header names with a salted hash of the request's value (`None`: header absent).
    pub vary: Vec<(String, Option<u64>)>,
    pub space: Option<AddressSpace>,
}

impl StoreJob {
    pub(crate) fn cost(&self) -> usize {
        self.response.body.len() + 512 + self.url.len() + self.response.head.headers.iter().map(|(k, v)| k.len() + v.len() + 16).sum::<usize>()
    }
}

/// A response found on disk.
pub(crate) struct DiskHit {
    pub response: Stored,
    /// Remaining freshness; zero when the entry must be revalidated.
    pub fresh_for: Duration,
    /// Request header values the entry varies on (they matched the present request).
    pub vary: Vec<(String, Option<String>)>,
    pub space: Option<AddressSpace>,
}

#[derive(Clone, Copy)]
struct Rec {
    tick: u64,
    len: u32,
    expires: u64,
    partition: u32,
    site: u32,
}

/// A change to the set of entries, kept until the journal takes it.
#[derive(Clone, Copy)]
enum Op {
    Insert(u64, Rec),
    Remove(u64),
}

/// Most operations kept for the journal; more and the next write is a whole snapshot.
const MAX_LOG: usize = 50_000;

#[derive(Default)]
struct Index {
    map: HashMap<u64, Rec>,
    lru: BTreeMap<u64, u64>,
    bytes: u64,
    logical: u64,
    tick: u64,
    sites: Vec<String>,
    site_ids: HashMap<String, u32>,
    /// Anything changed since the snapshot, a use of an entry (which moves it in the LRU order
    /// and is not journaled) included.
    dirty: bool,
    /// Inserts and removals since the last journal write or snapshot.
    log: Vec<Op>,
    /// The log overflowed: only a snapshot can bring the disk up to date.
    need_snapshot: bool,
    /// An entry was used since the snapshot (LRU order only; not journaled).
    touched: bool,
}

impl Index {
    fn intern(&mut self, s: &str) -> u32 {
        if let Some(&i) = self.site_ids.get(s) {
            return i;
        }
        let i = self.sites.len() as u32;
        self.sites.push(s.to_string());
        self.site_ids.insert(s.to_string(), i);
        i
    }

    fn note(&mut self, op: Op) {
        if self.log.len() >= MAX_LOG {
            self.log.clear();
            self.need_snapshot = true;
        } else {
            self.log.push(op);
        }
    }

    fn remove_quiet(&mut self, hash: u64) -> Option<Rec> {
        let r = self.map.remove(&hash)?;
        self.lru.remove(&r.tick);
        self.bytes -= alloc(u64::from(r.len));
        self.logical -= u64::from(r.len);
        self.dirty = true;
        Some(r)
    }

    fn remove(&mut self, hash: u64) -> Option<Rec> {
        let r = self.remove_quiet(hash)?;
        // Removals move the clock too, so that a journal can tell which snapshot it belongs to.
        self.tick += 1;
        self.note(Op::Remove(hash));
        Some(r)
    }

    fn insert(&mut self, hash: u64, mut r: Rec) {
        self.remove_quiet(hash);
        self.tick += 1;
        r.tick = self.tick;
        self.lru.insert(r.tick, hash);
        self.bytes += alloc(u64::from(r.len));
        self.logical += u64::from(r.len);
        self.map.insert(hash, r);
        self.dirty = true;
        self.note(Op::Insert(hash, r));
    }

    fn touch(&mut self, hash: u64) {
        if let Some(r) = self.map.get_mut(&hash) {
            self.lru.remove(&r.tick);
            self.tick += 1;
            r.tick = self.tick;
            self.lru.insert(self.tick, hash);
            self.dirty = true;
            self.touched = true;
        }
    }

    /// Removes least recently used entries until `bytes <= budget`; returns their hashes.
    fn evict_to(&mut self, budget: u64) -> Vec<u64> {
        let mut out = Vec::new();
        while self.bytes > budget {
            let Some((&t, &h)) = self.lru.iter().next() else { break };
            self.lru.remove(&t);
            self.remove(h);
            out.push(h);
        }
        out
    }
}

/// Counters, readable through `Profile::stats`.
#[derive(Default)]
pub(crate) struct DiskCounters {
    pub hits: AtomicU64,
    pub misses: AtomicU64,
    pub stores: AtomicU64,
    pub rejected: AtomicU64,
    pub evictions: AtomicU64,
    pub corrupt: AtomicU64,
}

/// The disk tier: an index in memory, entry files on disk.
pub(crate) struct DiskTier {
    root: PathBuf,
    salt: u64,
    budget: u64,
    max_entry: usize,
    writable: bool,
    idx: Mutex<Index>,
    /// Serialises read-modify-write operations on entry files.
    wlock: Mutex<()>,
    /// Whether `cache/dirty` exists: set before the first write after an index write, removed
    /// together with each clean index write (`flush`, shutdown).
    marker: AtomicBool,
    pub counters: DiskCounters,
    /// With a key, every file of the tier (entries, index and journal) is sealed.
    seal: Option<std::sync::Arc<super::seal::Seal>>,
    /// State of `cache/journal`; taken after `wlock`, before `idx`.
    journal: Mutex<Journal>,
}

/// What this process knows about the journal file.
struct Journal {
    /// Bytes of the file that are valid (header and whole records); 0: there is no usable
    /// journal, the next write is a snapshot.
    len: u64,
    /// When the last snapshot was written (or the tier opened).
    snapshot_at: std::time::Instant,
}

/// How much of the in-memory state [`DiskTier::persist`] writes and how hard it tries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Persist {
    /// Background writer: append to the journal, snapshot when it has grown or every few minutes
    /// if only the LRU order changed.
    Periodic,
    /// Flush and shutdown: append to the journal, which costs what changed; a snapshot only when
    /// there is no valid journal or the index is small.
    Exit,
    /// Always a full snapshot (after recovery).
    Snapshot,
}

/// A journal is compacted into a snapshot when it is longer than this and half the snapshot.
const JOURNAL_FLOOR: u64 = 256 * 1024;
/// Touches alone (LRU order) are snapshotted at most this often by the background writer.
const TOUCH_SNAPSHOT_EVERY: Duration = Duration::from_secs(300);
/// An exit snapshots a touched index without other changes when it has at most this many entries.
const EXIT_SNAPSHOT_ENTRIES: usize = 4096;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl DiskTier {
    /// Opens the tier in `root` (`<profile>/cache`). With `writable`, a dirty or damaged state is
    /// repaired on disk; otherwise it is only worked around in memory.
    #[cfg(test)]
    pub(crate) fn open(root: PathBuf, salt: u64, budget: u64, max_entry: usize, writable: bool) -> DiskTier {
        Self::open_keyed(root, salt, budget, max_entry, writable, None)
    }

    pub(crate) fn open_keyed(root: PathBuf, salt: u64, budget: u64, max_entry: usize, writable: bool, seal: Option<std::sync::Arc<super::seal::Seal>>) -> DiskTier {
        let t = DiskTier {
            root,
            salt,
            budget,
            max_entry,
            writable,
            idx: Mutex::new(Index::default()),
            wlock: Mutex::new(()),
            marker: AtomicBool::new(false),
            counters: DiskCounters::default(),
            seal,
            journal: Mutex::new(Journal { len: 0, snapshot_at: std::time::Instant::now() }),
        };
        let marker = t.root.join("dirty");
        let was_dirty = marker.exists();
        let mut recovered = was_dirty;
        let loaded = read_capped_pages(&t.root.join("index"), INDEX_FILE_MAX).and_then(|d| t.unwrap_file("index", d)).and_then(|d| decode_index(&d, salt));
        let have_dir = t.root.is_dir();
        match loaded {
            Some(mut idx) => {
                // Changes made after the snapshot: a damaged tail is worked around by looking at the files.
                let replayed = t.replay_journal(&mut idx);
                *lock(&t.idx) = idx;
                if (was_dirty || replayed == Replayed::Damaged) && have_dir {
                    t.reconcile();
                    recovered |= replayed == Replayed::Damaged;
                }
            }
            None if have_dir => {
                *lock(&t.idx) = Index::default();
                t.reconcile();
                recovered = true;
            }
            None => {}
        }
        if writable {
            let _ = create_private_dir(&t.root);
            t.marker.store(was_dirty, Ordering::Relaxed);
            let evicted = lock(&t.idx).evict_to(budget);
            let evicted_any = !evicted.is_empty();
            for h in evicted {
                let _ = fs::remove_file(t.path(h));
            }
            // After a crash or a lost index: write the repaired index now, so that the next start is fast.
            if recovered || evicted_any {
                t.persist(Persist::Snapshot);
            }
        }
        t
    }

    fn path(&self, hash: u64) -> PathBuf {
        self.root.join(format!("{:02x}", hash >> 56)).join(format!("{hash:016x}.e"))
    }

    pub(crate) fn key_hash(&self, partition: Option<&str>, url: &str) -> u64 {
        hash64(self.salt, &[partition.map_or(&b"\x00"[..], str::as_bytes), if partition.is_some() { b"P" } else { b"N" }, url.as_bytes()])
    }

    pub(crate) fn vary_hash(&self, value: Option<&str>) -> Option<u64> {
        value.map(|v| hash64(self.salt ^ 0x5a5a_5a5a, &[v.as_bytes()]))
    }

    /// Brings the index and the files in line after an unclean exit or a lost index: files the
    /// index does not know are adopted (their heads are read), entries without a file are
    /// dropped, leftovers of interrupted writes are deleted.
    /// The plain bytes of a file read from the tier (`None`: it does not open with the key).
    fn unwrap_file(&self, role: &str, data: PageVec<u8>) -> Option<PageVec<u8>> {
        match &self.seal {
            Some(s) => s.open_pages(role, data),
            None => Some(data),
        }
    }

    /// The bytes to write for a file of the tier.
    fn wrap_file(&self, role: &str, data: PageVec<u8>) -> PageVec<u8> {
        match &self.seal {
            Some(s) => s.seal_pages(role, &data),
            None => data,
        }
    }

    /// Reads and opens an entry file.
    fn read_entry(&self, path: &Path) -> Option<PageVec<u8>> {
        read_capped_pages(path, self.max_entry as u64 + READ_SLACK).and_then(|d| self.unwrap_file("entry", d))
    }

    /// The head of an entry file (sealed files are read and opened whole).
    fn head_of(&self, path: &Path) -> Option<Head> {
        if self.seal.is_none() {
            return head_of_file(path);
        }
        let data = self.read_entry(path)?;
        let p = parse_entry(&data)?;
        (p.body.len() as u64 == p.head.stored_len).then_some(p.head)
    }

    fn reconcile(&self) {
        let mut found: Vec<(u64, PathBuf)> = Vec::new();
        let Ok(shards) = fs::read_dir(&self.root) else { return };
        for shard in shards.flatten() {
            let sp = shard.path();
            if !sp.is_dir() {
                continue;
            }
            let Ok(files) = fs::read_dir(&sp) else { continue };
            for f in files.flatten() {
                let name = f.file_name().to_string_lossy().into_owned();
                let hash = name.strip_suffix(".e").filter(|s| s.len() == 16).and_then(|s| u64::from_str_radix(s, 16).ok());
                match hash {
                    Some(h) => found.push((h, f.path())),
                    None => {
                        if self.writable && name.starts_with(TMP_PREFIX) {
                            let _ = fs::remove_file(f.path());
                        }
                    }
                }
            }
        }
        let present: std::collections::HashSet<u64> = found.iter().map(|(h, _)| *h).collect();
        let mut idx = lock(&self.idx);
        let gone: Vec<u64> = idx.map.keys().filter(|h| !present.contains(h)).copied().collect();
        for h in gone {
            idx.remove(h);
        }
        let mut adopt: Vec<(u64, u64, PathBuf)> = Vec::new();
        for (h, p) in found {
            if !idx.map.contains_key(&h) {
                if let Some((stored_at, _)) = self.head_of(&p).map(|hd| (hd.stored_at, ())) {
                    adopt.push((stored_at, h, p));
                } else if self.writable {
                    let _ = fs::remove_file(&p);
                }
            }
        }
        adopt.sort();
        for (_, h, p) in adopt {
            let Some(head) = self.head_of(&p) else { continue };
            let Some(len) = fs::metadata(&p).ok().map(|m| m.len()) else { continue };
            // The name must be the hash of the key inside (also checks the salt).
            if self.key_hash(head.partition.as_deref(), &head.url) != h || len > u32::MAX as u64 {
                if self.writable {
                    let _ = fs::remove_file(&p);
                }
                continue;
            }
            let rec = self.rec_for(&mut idx, &head, len as u32);
            idx.insert(h, rec);
        }
        idx.dirty = true;
    }

    fn rec_for(&self, idx: &mut Index, head: &Head, len: u32) -> Rec {
        let partition = idx.intern(&head.partition.as_deref().map(site_of_key).unwrap_or_default());
        let site = idx.intern(&site_of_url(&head.url));
        Rec { tick: 0, len, expires: head.expires, partition, site }
    }

    /// Looks for `url` under `partition`. `cur` gives the present request's value of a header.
    pub(crate) fn get(&self, partition: Option<&str>, url: &str, cur: &dyn Fn(&str) -> Option<String>, now: u64) -> Option<DiskHit> {
        let hash = self.key_hash(partition, url);
        if !lock(&self.idx).map.contains_key(&hash) {
            self.counters.misses.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        let path = self.path(hash);
        let loaded = if self.seal.is_none() {
            // Head first, then the body straight into its own pages: a body stored as it is
            // stays where the file was read to, without being moved up past the head.
            read_split(&path, self.max_entry as u64 + READ_SLACK).map(|(head, body)| (head, Payload::Body(body)))
        } else {
            self.read_entry(&path).and_then(|data| {
                let p = parse_entry(&data)?;
                let (head, at) = (p.head, p.body_at);
                Some((head, Payload::Whole(data, at)))
            })
        };
        let (head, payload) = match loaded {
            Some(l) => l,
            None => {
                if !path.exists() {
                    // Deleted behind our back (or by another process): forget it.
                    lock(&self.idx).remove(hash);
                } else {
                    self.drop_corrupt(hash);
                }
                self.counters.misses.fetch_add(1, Ordering::Relaxed);
                return None;
            }
        };
        let head = &head;
        if head.raw_len > self.max_entry as u64 {
            // Larger than this profile allows (the cap was lowered, or the file lies): never decode it.
            self.drop_corrupt(hash);
            self.counters.misses.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        if head.url != url || head.partition.as_deref() != partition {
            // A hash collision (or a foreign file under this name): not ours, a miss.
            self.counters.misses.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        let vary_ok = head.vary.iter().all(|(n, h)| self.vary_hash(cur(n).as_deref()) == *h);
        if !vary_ok {
            self.counters.misses.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        let Some(body) = payload.into_body(head) else {
            self.drop_corrupt(hash);
            self.counters.misses.fetch_add(1, Ordering::Relaxed);
            return None;
        };
        let fresh_for = if head.stored_at > now.saturating_add(300) { 0 } else { head.expires.saturating_sub(now).min(MAX_FRESH_SECS) };
        let vary = head.vary.iter().map(|(n, _)| (n.clone(), cur(n))).collect();
        let response = stored(&head, body);
        let space = head.space;
        if self.writable {
            lock(&self.idx).touch(hash);
        }
        self.counters.hits.fetch_add(1, Ordering::Relaxed);
        Some(DiskHit { response, fresh_for: Duration::from_secs(fresh_for), vary, space })
    }

    fn drop_corrupt(&self, hash: u64) {
        lock(&self.idx).remove(hash);
        self.counters.corrupt.fetch_add(1, Ordering::Relaxed);
        if self.writable {
            let _ = fs::remove_file(self.path(hash));
        }
    }

    /// Writes an entry. Returns whether it was stored.
    pub(crate) fn put(&self, job: &StoreJob, comp: &mut Compressor, now: u64) -> bool {
        if !self.writable || job.response.body.len() > self.max_entry {
            self.counters.rejected.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        let hash = self.key_hash(job.partition.as_deref(), &job.url);
        let (prefix, packed) = encode_parts(job, comp, now);
        let body: &[u8] = packed.as_deref().unwrap_or(&job.response.body);
        // A sealed file is one encrypted buffer; a plain one is written as it lies, head then body.
        let sealed = self.seal.as_ref().map(|s| {
            let mut whole = PageVec::with_capacity(prefix.len() + body.len());
            whole.extend_from_slice(&prefix);
            whole.extend_from_slice(body);
            s.seal_pages("entry", &whole)
        });
        let size = sealed.as_ref().map_or(prefix.len() + body.len(), |s| s.len());
        if alloc(size as u64) > self.budget / 2 || size > u32::MAX as usize {
            self.counters.rejected.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        let _w = lock(&self.wlock);
        self.ensure_marker();
        let written = match &sealed {
            Some(bytes) => atomic_write_mkdir(&self.path(hash), bytes, false),
            None => atomic_write_parts_mkdir(&self.path(hash), &[&prefix, body], false),
        };
        if written.is_err() {
            self.counters.rejected.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        let victims = {
            let mut idx = lock(&self.idx);
            let partition = idx.intern(&job.partition.as_deref().map(site_of_key).unwrap_or_default());
            let site = idx.intern(&site_of_url(&job.url));
            let rec = Rec { tick: 0, len: size as u32, expires: now + job.fresh_for.as_secs(), partition, site };
            idx.insert(hash, rec);
            idx.evict_to(self.budget)
        };
        self.counters.stores.fetch_add(1, Ordering::Relaxed);
        for v in victims {
            self.counters.evictions.fetch_add(1, Ordering::Relaxed);
            let _ = fs::remove_file(self.path(v));
        }
        true
    }

    /// A `304` arrived for the entry: merge its headers, recompute freshness, and rewrite the
    /// head (the body bytes are copied as they are). With `want` the updated response is
    /// returned. `None` if there is no usable entry.
    ///
    /// `asked` is what the request had: the answer is about that response only. The entry can be
    /// an older one, if the newer one was not written; it goes then.
    pub(crate) fn refresh(&self, partition: Option<&str>, url: &str, asked: &Validators, not_modified: &[(String, String)], now: u64, want: bool) -> Option<Stored> {
        if !self.writable {
            return None;
        }
        let hash = self.key_hash(partition, url);
        let _w = lock(&self.wlock);
        let path = self.path(hash);
        let data = self.read_entry(&path)?;
        let mut parsed = parse_entry(&data)?;
        if parsed.head.raw_len > self.max_entry as u64 {
            return None;
        }
        if parsed.head.url != url || parsed.head.partition.as_deref() != partition {
            return None;
        }
        if Validators::from_headers(&parsed.head.headers) != *asked {
            lock(&self.idx).remove(hash);
            let _ = fs::remove_file(&path);
            return None;
        }
        crate::cache::merge_not_modified(&mut parsed.head.headers, not_modified);
        let fresh = crate::cache::policy(&parsed.head.headers, std::time::UNIX_EPOCH + Duration::from_secs(now)).map_or(Duration::ZERO, |p| p.fresh_for);
        let validators = Validators::from_headers(&parsed.head.headers);
        if fresh.is_zero() && validators.is_empty() {
            lock(&self.idx).remove(hash);
            let _ = fs::remove_file(&path);
            return None;
        }
        parsed.head.expires = now + fresh.as_secs();
        parsed.head.stored_at = now;
        let response = if want {
            Some(stored(&parsed.head, decode_body(&parsed.head, parsed.body)?))
        } else {
            None
        };
        let bytes = self.wrap_file("entry", write_entry(&parsed.head, &data[parsed.body_at..]));
        self.ensure_marker();
        if bytes.len() > u32::MAX as usize || atomic_write_mkdir(&path, &bytes, false).is_err() {
            return response;
        }
        let victims = {
            let mut idx = lock(&self.idx);
            let rec = self.rec_for(&mut idx, &parsed.head, bytes.len() as u32);
            idx.insert(hash, rec);
            idx.evict_to(self.budget)
        };
        for v in victims {
            let _ = fs::remove_file(self.path(v));
        }
        response
    }

    /// Deletes the entries of `site` (as partition or as URL site), or all of them.
    pub(crate) fn clear(&self, site: Option<&str>) {
        if !self.writable {
            return;
        }
        let _w = lock(&self.wlock);
        let victims: Vec<u64> = {
            let mut idx = lock(&self.idx);
            let hashes: Vec<u64> = match site {
                None => idx.map.keys().copied().collect(),
                Some(s) => {
                    let want = site_of_key(s);
                    let ids: Vec<u32> = idx.sites.iter().enumerate().filter(|(_, n)| **n == want).map(|(i, _)| i as u32).collect();
                    idx.map.iter().filter(|(_, r)| ids.contains(&r.partition) || ids.contains(&r.site)).map(|(h, _)| *h).collect()
                }
            };
            for h in &hashes {
                idx.remove(*h);
            }
            hashes
        };
        for h in victims {
            let _ = fs::remove_file(self.path(h));
        }
        if site.is_none() {
            // Anything else under the cache directory (orphans) goes too.
            if let Ok(shards) = fs::read_dir(&self.root) {
                for s in shards.flatten() {
                    if s.path().is_dir() {
                        let _ = fs::remove_dir_all(s.path());
                    }
                }
            }
        }
    }

    /// Creates `cache/dirty` before the first write that the index on disk does not know about.
    /// Call with `wlock` held.
    fn ensure_marker(&self) {
        if !self.marker.swap(true, Ordering::Relaxed) {
            let _ = open_private_rw(&self.root.join("dirty"));
        }
    }

    /// Brings the index on disk up to date: what changed since goes to `cache/journal` (a few
    /// bytes per entry, appended, no fsync) or, when that is not possible or not worth it, into a
    /// new `cache/index`. Afterwards the open marker is removed: a process that ends now leaves a
    /// cache that needs no repair. Snapshot, journal and marker are handled under `wlock`, so no
    /// entry can be written in between.
    pub(crate) fn persist(&self, mode: Persist) {
        if !self.writable {
            return;
        }
        let _w = lock(&self.wlock);
        let mut jr = lock(&self.journal);
        let mut idx = lock(&self.idx);
        let ops = std::mem::take(&mut idx.log);
        let snapshot_len = idx.map.len() as u64 * 36;
        let touch_due = idx.touched
            && match mode {
                Persist::Periodic => jr.snapshot_at.elapsed() >= TOUCH_SNAPSHOT_EVERY,
                Persist::Exit => idx.map.len() <= EXIT_SNAPSHOT_ENTRIES,
                Persist::Snapshot => true,
            };
        let grown = mode == Persist::Periodic && jr.len > JOURNAL_FLOOR.max(snapshot_len / 2);
        let snapshot = mode == Persist::Snapshot || idx.need_snapshot || jr.len == 0 || grown || touch_due;
        let mut ok = true;
        if snapshot {
            // Nothing else has numbers of names now: the log was taken above, for this.
            let Index { map, sites, site_ids, .. } = &mut *idx;
            super::names::compact(sites, site_ids, map.values_mut().flat_map(|r| [&mut r.partition, &mut r.site]));
            let bytes = self.wrap_file("index", PageVec::from(&encode_index(&idx, self.salt)[..]));
            ok = atomic_write_mkdir(&self.root.join("index"), &bytes, false).is_ok();
            if ok {
                // The journal restarts empty, tied to this snapshot's clock.
                let head = journal_header(self.salt, idx.tick);
                ok = atomic_write_mkdir(&self.root.join("journal"), &head, false).is_ok();
                jr.len = if ok { head.len() as u64 } else { 0 };
                jr.snapshot_at = std::time::Instant::now();
                idx.dirty = false;
                idx.touched = false;
                idx.need_snapshot = false;
            }
        } else if !ops.is_empty() {
            let rec = self.journal_record(&idx, &ops);
            match append_journal(&self.root.join("journal"), jr.len, &rec) {
                Ok(()) => jr.len += rec.len() as u64,
                Err(_) => {
                    jr.len = 0;
                    ok = false;
                }
            }
        }
        if !ok {
            // Keep what was not written for the next try.
            idx.need_snapshot = true;
            return;
        }
        drop(idx);
        drop(jr);
        if self.marker.swap(false, Ordering::Relaxed) {
            let _ = fs::remove_file(self.root.join("dirty"));
        }
    }

    /// One journal record for `ops`: `len u32 | stored payload | CRC-32 of len and payload`.
    fn journal_record(&self, idx: &Index, ops: &[Op]) -> Vec<u8> {
        let mut w = Wr::new();
        w.varint(ops.len() as u64);
        for op in ops {
            match op {
                Op::Insert(h, r) => {
                    w.u8(1);
                    w.u64(*h);
                    w.u64(r.tick);
                    w.u32(r.len);
                    w.u64(r.expires);
                    w.str(&idx.sites[r.partition as usize]);
                    w.str(&idx.sites[r.site as usize]);
                }
                Op::Remove(h) => {
                    w.u8(2);
                    w.u64(*h);
                }
            }
        }
        let stored = match &self.seal {
            Some(s) => s.seal("journal", &w.0),
            None => w.0,
        };
        let mut rec = Vec::with_capacity(stored.len() + 8);
        rec.extend_from_slice(&(stored.len() as u32).to_le_bytes());
        rec.extend_from_slice(&stored);
        let crc = crc32fast::hash(&rec);
        rec.extend_from_slice(&crc.to_le_bytes());
        rec
    }

    /// Applies `cache/journal` to an index loaded from the snapshot. Records are applied up to
    /// the first one that fails its checks (a torn append after a crash); everything after it is
    /// lost and the caller repairs from the files.
    fn replay_journal(&self, idx: &mut Index) -> Replayed {
        let mut jr = lock(&self.journal);
        jr.len = 0;
        let Some(data) = read_capped_pages(&self.root.join("journal"), INDEX_FILE_MAX) else { return Replayed::None };
        let head = journal_header(self.salt, idx.tick);
        if data.len() < head.len() || data[..head.len()] != head[..] {
            // A complete header of another snapshot (written before a crash between snapshot and
            // reset) says that the snapshot already has everything that matters. Anything else (an
            // empty or short file, junk) is damage: changes may be missing, so the files are looked at.
            let whole = data.len() >= head.len() && data[..8] == head[..8] && data[8..16] == head[8..16] && {
                let crc = crc32fast::hash(&data[..24]);
                data[24..28] == crc.to_le_bytes()
            };
            return if whole { Replayed::Stale } else { Replayed::Damaged };
        }
        let mut at = head.len();
        let mut applied = 0usize;
        while at < data.len() {
            let Some(n) = data.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize) else { return Replayed::Damaged };
            let Some(end) = at.checked_add(4).and_then(|v| v.checked_add(n)).and_then(|v| v.checked_add(4)).filter(|e| *e <= data.len()) else { return Replayed::Damaged };
            let crc = u32::from_le_bytes([data[end - 4], data[end - 3], data[end - 2], data[end - 1]]);
            if crc32fast::hash(&data[at..end - 4]) != crc {
                return Replayed::Damaged;
            }
            let stored = &data[at + 4..end - 4];
            let payload = match &self.seal {
                Some(s) => s.open("journal", stored),
                None => Some(stored.to_vec()),
            };
            let Some(payload) = payload else { return Replayed::Damaged };
            if !apply_ops(idx, &payload) {
                return Replayed::Damaged;
            }
            applied += 1;
            at = end;
        }
        jr.len = data.len() as u64;
        if applied > 0 {
            idx.dirty = true;
            Replayed::Applied
        } else {
            Replayed::None
        }
    }

    /// `(entries, logical bytes, bytes occupied on disk in whole blocks)`.
    pub(crate) fn usage(&self) -> (usize, u64, u64) {
        let i = lock(&self.idx);
        (i.map.len(), i.logical, i.bytes)
    }

    /// Heap bytes the index uses.
    pub(crate) fn memory_bytes(&self) -> usize {
        let i = lock(&self.idx);
        i.map.capacity() * (std::mem::size_of::<Rec>() + 9) + i.lru.len() * 48 + i.sites.iter().map(|s| s.len() + 56).sum::<usize>()
    }

    pub(crate) fn len(&self) -> usize {
        lock(&self.idx).map.len()
    }
}

// ------------------------------------------------------------------------- entry format

pub(crate) struct Head {
    partition: Option<String>,
    url: String,
    final_url: String,
    mime: String,
    charset: Option<String>,
    status: u16,
    space: Option<AddressSpace>,
    codec: Codec,
    expires: u64,
    stored_at: u64,
    raw_len: u64,
    stored_len: u64,
    body_crc: u32,
    headers: Vec<(String, String)>,
    vary: Vec<(String, Option<u64>)>,
}

fn stored(head: &Head, body: PageVec<u8>) -> Stored {
    let head = Response {
        status: head.status,
        headers: head.headers.clone(),
        body: Vec::new(),
        final_url: head.final_url.clone(),
        mime: head.mime.clone(),
        charset: head.charset.clone(),
    };
    Stored { head, body: Arc::new(body) }
}

struct Parsed<'a> {
    head: Head,
    body_at: usize,
    body: &'a [u8],
}

fn space_byte(s: Option<AddressSpace>) -> u8 {
    match s {
        None => 255,
        Some(AddressSpace::Loopback) => 0,
        Some(AddressSpace::Local) => 1,
        Some(AddressSpace::Public) => 2,
    }
}

fn space_from(b: u8) -> Option<Option<AddressSpace>> {
    match b {
        255 => Some(None),
        0 => Some(Some(AddressSpace::Loopback)),
        1 => Some(Some(AddressSpace::Local)),
        2 => Some(Some(AddressSpace::Public)),
        _ => None,
    }
}

fn codec_from(b: u8) -> Option<Codec> {
    [Codec::Stored, Codec::Fast, Codec::Dense].into_iter().find(|&c| c as u8 == b)
}

/// Text-like content that deflates well; images, fonts in woff/woff2 and archives are not.
fn compressible(mime: &str) -> bool {
    let m = mime.trim().to_ascii_lowercase();
    m.starts_with("text/")
        || m.ends_with("+json")
        || m.ends_with("+xml")
        || matches!(
            m.as_str(),
            "application/json"
                | "application/javascript"
                | "application/x-javascript"
                | "application/ecmascript"
                | "application/xml"
                | "application/wasm"
                | "application/x-www-form-urlencoded"
                | "font/ttf"
                | "font/otf"
                | "application/x-font-ttf"
                | "application/vnd.ms-fontobject"
                | "image/x-icon"
                | "image/vnd.microsoft.icon"
                | "image/bmp"
        )
}

fn write_head(h: &Head) -> Vec<u8> {
    let mut w = Wr::new();
    match &h.partition {
        Some(p) => {
            w.u8(1);
            w.str(p);
        }
        None => w.u8(0),
    }
    w.str(&h.url);
    w.str(&h.final_url);
    w.str(&h.mime);
    match &h.charset {
        Some(c) => {
            w.u8(1);
            w.str(c);
        }
        None => w.u8(0),
    }
    w.varint(u64::from(h.status));
    w.u8(space_byte(h.space));
    w.u8(h.codec as u8);
    w.varint(h.expires);
    w.varint(h.stored_at);
    w.varint(h.raw_len);
    w.varint(h.stored_len);
    w.u32(h.body_crc);
    w.varint(h.headers.len() as u64);
    for (k, v) in &h.headers {
        w.str(k);
        w.str(v);
    }
    w.varint(h.vary.len() as u64);
    for (n, hash) in &h.vary {
        w.str(n);
        match hash {
            Some(x) => {
                w.u8(1);
                w.u64(*x);
            }
            None => w.u8(0),
        }
    }
    w.0
}

fn read_head(d: &[u8]) -> Option<Head> {
    let mut r = Rd::new(d);
    let partition = match r.u8()? {
        0 => None,
        1 => Some(r.str(MAX_STR)?),
        _ => return None,
    };
    let url = r.str(MAX_STR)?;
    let final_url = r.str(MAX_STR)?;
    let mime = r.str(MAX_STR)?;
    let charset = match r.u8()? {
        0 => None,
        1 => Some(r.str(MAX_STR)?),
        _ => return None,
    };
    let status = u16::try_from(r.varint()?).ok()?;
    let space = space_from(r.u8()?)?;
    let codec = codec_from(r.u8()?)?;
    let expires = r.varint()?;
    let stored_at = r.varint()?;
    let raw_len = r.varint()?;
    let stored_len = r.varint()?;
    let body_crc = r.u32()?;
    let n = usize::try_from(r.varint()?).ok()?;
    if n > 4096 {
        return None;
    }
    let mut headers = Vec::with_capacity(n.min(64));
    for _ in 0..n {
        headers.push((r.str(MAX_STR)?, r.str(MAX_STR)?));
    }
    let nv = usize::try_from(r.varint()?).ok()?;
    if nv > 64 {
        return None;
    }
    let mut vary = Vec::with_capacity(nv);
    for _ in 0..nv {
        let name = r.str(256)?;
        let h = match r.u8()? {
            0 => None,
            1 => Some(r.u64()?),
            _ => return None,
        };
        vary.push((name, h));
    }
    if r.remaining() != 0 || raw_len > HARD_MAX_RAW as u64 {
        return None;
    }
    Some(Head { partition, url, final_url, mime, charset, status, space, codec, expires, stored_at, raw_len, stored_len, body_crc, headers, vary })
}

/// The bytes of an entry file before its body: magic, head length, head checksum, head.
fn entry_prefix(head: &Head) -> Vec<u8> {
    let h = write_head(head);
    let mut out = Vec::with_capacity(PREFIX + h.len());
    out.extend_from_slice(ENTRY_MAGIC);
    out.extend_from_slice(&(h.len() as u32).to_le_bytes());
    out.extend_from_slice(&crc32fast::hash(&h).to_le_bytes());
    out.extend_from_slice(&h);
    out
}

fn write_entry(head: &Head, stored_body: &[u8]) -> PageVec<u8> {
    let prefix = entry_prefix(head);
    let mut out = PageVec::with_capacity(prefix.len() + stored_body.len());
    out.extend_from_slice(&prefix);
    out.extend_from_slice(stored_body);
    out
}

/// An entry file in two parts: what comes before the body, and the body when it was packed
/// (`None`: the body is the response's own, written from where it lies without a copy).
type EntryParts = (Vec<u8>, Option<PageVec<u8>>);

/// The whole entry file in one buffer (for sealing, and the tests).
#[cfg(test)]
fn encode_entry(job: &StoreJob, comp: &mut Compressor, now: u64) -> PageVec<u8> {
    let (prefix, packed) = encode_parts(job, comp, now);
    let body: &[u8] = packed.as_deref().unwrap_or(&job.response.body);
    let mut out = PageVec::with_capacity(prefix.len() + body.len());
    out.extend_from_slice(&prefix);
    out.extend_from_slice(body);
    out
}

fn encode_parts(job: &StoreJob, comp: &mut Compressor, now: u64) -> EntryParts {
    let body = &job.response.body;
    let mut packed = PageVec::new();
    let mut codec = Codec::Stored;
    if body.len() >= 128 && compressible(&job.response.head.mime) {
        // Not worth it if it saves less than 1/16.
        packed = PageVec::<u8>::zeroed(body.len() - body.len() / 16);
        if let Some(n) = comp.compress_into(Codec::Dense, body, &mut packed) {
            packed.truncate(n);
            codec = Codec::Dense;
        }
    }
    let stored: &[u8] = if codec == Codec::Stored { body } else { &packed };
    let head = Head {
        partition: job.partition.clone(),
        url: job.url.clone(),
        final_url: job.response.head.final_url.clone(),
        mime: job.response.head.mime.clone(),
        charset: job.response.head.charset.clone(),
        status: job.response.head.status,
        space: job.space,
        codec,
        expires: now + job.fresh_for.as_secs(),
        stored_at: now,
        raw_len: body.len() as u64,
        stored_len: stored.len() as u64,
        body_crc: crc32fast::hash(stored),
        headers: job.response.head.headers.clone(),
        vary: job.vary.clone(),
    };
    (entry_prefix(&head), (codec != Codec::Stored).then_some(packed))
}

/// Checks the prefix, the head checksum and the exact length; the body checksum is checked by
/// [`decode_body`].
fn parse_entry(data: &[u8]) -> Option<Parsed<'_>> {
    if data.len() < PREFIX || &data[..4] != ENTRY_MAGIC {
        return None;
    }
    let head_len = u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize;
    let crc = u32::from_le_bytes([data[8], data[9], data[10], data[11]]);
    if head_len > MAX_HEAD || data.len() < PREFIX + head_len {
        return None;
    }
    let head_bytes = &data[PREFIX..PREFIX + head_len];
    if crc32fast::hash(head_bytes) != crc {
        return None;
    }
    let head = read_head(head_bytes)?;
    let body_at = PREFIX + head_len;
    if (data.len() - body_at) as u64 != head.stored_len {
        return None;
    }
    Some(Parsed { head, body_at, body: &data[body_at..] })
}

/// The decoded body of the entry `data` holds. One stored as it is stays in the buffer it was
/// read into.
/// What was read of an entry file.
enum Payload {
    /// The stored body alone (the head was read before it).
    Body(PageVec<u8>),
    /// The whole file and where the body starts in it.
    Whole(PageVec<u8>, usize),
}

impl Payload {
    fn into_body(self, head: &Head) -> Option<PageVec<u8>> {
        match self {
            Payload::Whole(data, at) => take_body(head, at, data),
            Payload::Body(b) if head.codec != Codec::Stored => decode_body(head, &b),
            Payload::Body(b) => (crc32fast::hash(&b) == head.body_crc && head.raw_len == b.len() as u64).then_some(b),
        }
    }
}

/// Reads an unsealed entry file in two steps: the head (checked), then the body into pages of its own.
fn read_split(path: &Path, max: u64) -> Option<(Head, PageVec<u8>)> {
    let mut f = File::open(path).ok()?;
    let total = f.metadata().ok()?.len();
    if total > max || total < PREFIX as u64 {
        return None;
    }
    let mut pre = [0u8; PREFIX];
    f.read_exact(&mut pre).ok()?;
    if &pre[..4] != ENTRY_MAGIC {
        return None;
    }
    let head_len = u32::from_le_bytes([pre[4], pre[5], pre[6], pre[7]]) as usize;
    let crc = u32::from_le_bytes([pre[8], pre[9], pre[10], pre[11]]);
    if head_len > MAX_HEAD || (PREFIX + head_len) as u64 > total {
        return None;
    }
    let mut h = vec![0u8; head_len];
    f.read_exact(&mut h).ok()?;
    if crc32fast::hash(&h) != crc {
        return None;
    }
    let head = read_head(&h)?;
    let body_len = usize::try_from(total - (PREFIX + head_len) as u64).ok()?;
    if body_len as u64 != head.stored_len {
        return None;
    }
    let mut body = PageVec::<u8>::zeroed(body_len);
    f.read_exact(&mut body).ok()?;
    Some((head, body))
}

fn take_body(head: &Head, body_at: usize, mut data: PageVec<u8>) -> Option<PageVec<u8>> {
    if head.codec != Codec::Stored {
        return decode_body(head, &data[body_at..]);
    }
    let len = data.len() - body_at;
    if crc32fast::hash(&data[body_at..]) != head.body_crc || head.raw_len != len as u64 {
        return None;
    }
    data.copy_within(body_at.., 0);
    data.truncate(len);
    data.shrink_to_fit();
    Some(data)
}

fn decode_body(head: &Head, body: &[u8]) -> Option<PageVec<u8>> {
    if crc32fast::hash(body) != head.body_crc {
        return None;
    }
    let raw = usize::try_from(head.raw_len).ok()?;
    if head.codec == Codec::Stored {
        return (raw == body.len()).then(|| PageVec::from(body));
    }
    let mut out = PageVec::<u8>::zeroed(raw);
    decompress(head.codec, body, &mut out).ok()?;
    Some(out)
}

/// Reads and checks only the head of an entry file, and that the file has the right length.
fn head_of_file(path: &Path) -> Option<Head> {
    let mut f = File::open(path).ok()?;
    let total = f.metadata().ok()?.len();
    let mut pre = [0u8; PREFIX];
    f.read_exact(&mut pre).ok()?;
    if &pre[..4] != ENTRY_MAGIC {
        return None;
    }
    let head_len = u32::from_le_bytes([pre[4], pre[5], pre[6], pre[7]]) as usize;
    let crc = u32::from_le_bytes([pre[8], pre[9], pre[10], pre[11]]);
    if head_len > MAX_HEAD || (PREFIX + head_len) as u64 > total {
        return None;
    }
    let mut h = vec![0u8; head_len];
    f.read_exact(&mut h).ok()?;
    if crc32fast::hash(&h) != crc {
        return None;
    }
    let head = read_head(&h)?;
    (total - (PREFIX + head_len) as u64 == head.stored_len).then_some(head)
}

// ------------------------------------------------------------------------- index file

fn encode_index(idx: &Index, salt: u64) -> Vec<u8> {
    let mut w = Wr::new();
    w.u64(salt);
    w.u64(idx.tick);
    w.varint(idx.sites.len() as u64);
    for s in &idx.sites {
        w.str(s);
    }
    w.varint(idx.map.len() as u64);
    w.0.reserve(idx.map.len() * 36);
    for (h, r) in &idx.map {
        w.u64(*h);
        w.u64(r.tick);
        w.u32(r.len);
        w.u64(r.expires);
        w.u32(r.partition);
        w.u32(r.site);
    }
    seal(INDEX_MAGIC, INDEX_VERSION, &w.0)
}

fn decode_index(data: &[u8], salt: u64) -> Option<Index> {
    let (INDEX_VERSION, payload) = unseal(INDEX_MAGIC, data)? else { return None };
    let mut r = Rd::new(payload);
    if r.u64()? != salt {
        return None;
    }
    let tick = r.u64()?;
    if tick >= 1 << 62 {
        return None; // would overflow the counter
    }
    let mut idx = Index { tick, ..Index::default() };
    let ns = usize::try_from(r.varint()?).ok()?;
    if ns > payload.len() {
        return None;
    }
    for _ in 0..ns {
        let s = r.str(MAX_STR)?;
        idx.intern(&s);
    }
    let n = usize::try_from(r.varint()?).ok()?;
    if n > r.remaining() / 36 {
        return None;
    }
    idx.map.reserve(n);
    for _ in 0..n {
        let (h, tick, len, expires, partition, site) = (r.u64()?, r.u64()?, r.u32()?, r.u64()?, r.u32()?, r.u32()?);
        if partition as usize >= idx.sites.len() || site as usize >= idx.sites.len() || tick > idx.tick || idx.lru.contains_key(&tick) {
            return None;
        }
        idx.lru.insert(tick, h);
        idx.bytes += alloc(u64::from(len));
        idx.logical += u64::from(len);
        idx.map.insert(h, Rec { tick, len, expires, partition, site });
    }
    (r.remaining() == 0).then_some(idx)
}

// ------------------------------------------------------------------------- journal file

const JOURNAL_MAGIC: &[u8; 4] = b"LNCJ";
const JOURNAL_VERSION: u32 = 1;

/// What replaying the journal found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Replayed {
    /// No journal, or an empty one.
    None,
    /// Records were applied.
    Applied,
    /// A journal of another snapshot: ignored.
    Stale,
    /// A record failed its checks; the ones before it were applied.
    Damaged,
}

/// `magic | version u32 | salt u64 | clock of the snapshot u64 | CRC-32`: 28 bytes.
fn journal_header(salt: u64, base_tick: u64) -> Vec<u8> {
    let mut v = Vec::with_capacity(28);
    v.extend_from_slice(JOURNAL_MAGIC);
    v.extend_from_slice(&JOURNAL_VERSION.to_le_bytes());
    v.extend_from_slice(&salt.to_le_bytes());
    v.extend_from_slice(&base_tick.to_le_bytes());
    let crc = crc32fast::hash(&v);
    v.extend_from_slice(&crc.to_le_bytes());
    v
}

/// Appends `rec` at `at` (the end of the valid part; anything after it is cut off first).
fn append_journal(path: &Path, at: u64, rec: &[u8]) -> std::io::Result<()> {
    use std::io::{Seek, SeekFrom, Write};
    let mut f = std::fs::OpenOptions::new().write(true).open(path)?;
    f.set_len(at)?;
    f.seek(SeekFrom::Start(at))?;
    f.write_all(rec)
}

/// Applies the operations of one record; `false` if it is malformed (nothing is trusted then).
fn apply_ops(idx: &mut Index, payload: &[u8]) -> bool {
    let mut r = Rd::new(payload);
    let Some(n) = r.varint() else { return false };
    if n > payload.len() as u64 {
        return false;
    }
    // Check everything before changing anything, so that a bad record applies not at all.
    let mut ops: Vec<(u8, u64, Option<(u64, u32, u64, String, String)>)> = Vec::new();
    for _ in 0..n {
        match r.u8() {
            Some(1) => {
                let (Some(h), Some(tick), Some(len), Some(expires), Some(part), Some(site)) = (r.u64(), r.u64(), r.u32(), r.u64(), r.str(MAX_STR), r.str(MAX_STR)) else { return false };
                if tick >= 1 << 62 {
                    return false;
                }
                ops.push((1, h, Some((tick, len, expires, part, site))));
            }
            Some(2) => {
                let Some(h) = r.u64() else { return false };
                ops.push((2, h, None));
            }
            _ => return false,
        }
    }
    if r.remaining() != 0 {
        return false;
    }
    for (kind, h, ins) in ops {
        match (kind, ins) {
            (1, Some((tick, len, expires, part, site))) => {
                idx.remove_quiet(h);
                if idx.lru.contains_key(&tick) {
                    // A clock value used twice cannot happen in a journal this process wrote.
                    idx.need_snapshot = true;
                    continue;
                }
                let (partition, site) = (idx.intern(&part), idx.intern(&site));
                idx.tick = idx.tick.max(tick);
                idx.lru.insert(tick, h);
                idx.bytes += alloc(u64::from(len));
                idx.logical += u64::from(len);
                idx.map.insert(h, Rec { tick, len, expires, partition, site });
            }
            _ => {
                idx.remove_quiet(h);
                idx.tick += 1;
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resp(body: &[u8], mime: &str) -> Response {
        Response {
            status: 200,
            headers: vec![("etag".into(), "\"x\"".into()), ("cache-control".into(), "max-age=60".into())],
            body: body.to_vec(),
            final_url: "https://a.example/x".into(),
            mime: mime.into(),
            charset: Some("utf-8".into()),
        }
    }

    fn job(partition: Option<&str>, url: &str, body: &[u8], mime: &str) -> StoreJob {
        StoreJob {
            partition: partition.map(str::to_string),
            url: url.into(),
            response: resp(body, mime).into(),
            fresh_for: Duration::from_secs(60),
            vary: vec![],
            space: Some(AddressSpace::Public),
        }
    }

    #[test]
    fn entry_roundtrip_compressed_and_stored() {
        let mut c = Compressor::new();
        let text = "hello world ".repeat(500);
        for (body, mime, small) in [(text.as_bytes(), "text/html", true), (&[7u8; 5000][..], "image/png", false), (b"tiny", "text/plain", false)] {
            let bytes = encode_entry(&job(Some("https://p.example"), "https://a.example/x", body, mime), &mut c, 1000);
            let p = parse_entry(&bytes).unwrap();
            assert_eq!(&*decode_body(&p.head, p.body).unwrap(), body);
            assert_eq!(p.head.partition.as_deref(), Some("https://p.example"));
            assert_eq!(p.head.expires, 1060);
            assert_eq!(p.head.codec != Codec::Stored, small, "{mime}");
        }
    }

    #[test]
    fn every_truncation_and_bit_flip_is_detected() {
        let mut c = Compressor::new();
        let body = "abc def ghi ".repeat(100);
        let bytes = encode_entry(&job(None, "https://a.example/x", body.as_bytes(), "text/css"), &mut c, 5);
        for cut in 0..bytes.len() {
            assert!(parse_entry(&bytes[..cut]).is_none(), "truncated at {cut}");
        }
        for i in 0..bytes.len() {
            let mut b = bytes.clone();
            b[i] ^= 0x10;
            let ok = parse_entry(&b).is_some_and(|p| decode_body(&p.head, p.body).is_some_and(|x| *x == *body.as_bytes()));
            assert!(!ok, "flip at {i} went unnoticed");
        }
        let mut longer = bytes.clone();
        longer.push(0);
        assert!(parse_entry(&longer).is_none());
    }

    #[test]
    fn index_roundtrip_and_damage() {
        let mut idx = Index::default();
        let s = idx.intern("a.example");
        idx.insert(11, Rec { tick: 0, len: 5000, expires: 9, partition: s, site: s });
        idx.insert(22, Rec { tick: 0, len: 10, expires: 9, partition: s, site: s });
        let bytes = encode_index(&idx, 77);
        let back = decode_index(&bytes, 77).unwrap();
        assert_eq!(back.map.len(), 2);
        assert_eq!(back.bytes, idx.bytes);
        assert!(decode_index(&bytes, 78).is_none(), "wrong salt");
        for cut in 0..bytes.len() {
            assert!(decode_index(&bytes[..cut], 77).is_none());
        }
    }

    fn asked(etag: &str) -> Validators {
        Validators { etag: Some(etag.into()), last_modified: None }
    }

    #[test]
    fn a_304_for_a_newer_response_drops_the_older_entry() {
        let dir = scratch("stale");
        let t = DiskTier::open(dir.join("cache"), 9, 1 << 30, 1 << 20, true);
        let mut c = Compressor::new();
        let url = "https://a.example/x";
        let fresh = [("cache-control".to_string(), "max-age=900".to_string())];
        assert!(t.put(&job(None, url, b"old", "text/plain"), &mut c, 1000));
        let r = t.refresh(None, url, &asked("\"x\""), &fresh, 2000, true);
        assert!(r.is_some_and(|r| r.body[..] == *b"old"));
        // The body that goes with "y" was too large for the queue.
        assert!(t.refresh(None, url, &asked("\"y\""), &fresh, 2000, true).is_none());
        assert!(t.get(None, url, &|_| None, 2000).is_none() && t.len() == 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_snapshot_forgets_the_names_of_sites_that_are_gone() {
        let dir = scratch("names");
        let (salt, budget) = (9, 40 * BLOCK);
        let t = DiskTier::open(dir.join("cache"), salt, budget, 1 << 20, true);
        let mut c = Compressor::new();
        let url = |i: usize| format!("https://s{i}.example/x");
        for i in 0..300 {
            assert!(t.put(&job(Some(&format!("https://p{i}.example")), &url(i), b"x", "text/plain"), &mut c, 1000));
        }
        assert!(t.len() <= 40 && lock(&t.idx).sites.len() >= 600);
        t.persist(Persist::Snapshot);
        // `len` takes the same lock.
        let left = t.len();
        assert!(lock(&t.idx).sites.len() <= 2 * left);
        // The entries that are left still have theirs, here and in the file.
        let t2 = DiskTier::open(dir.join("cache"), salt, budget, 1 << 20, true);
        for t in [t, t2] {
            let before = t.len();
            t.clear(Some("https://p299.example"));
            assert_eq!(t.len(), before - 1);
            t.clear(Some("https://s298.example"));
            assert_eq!(t.len(), before - 2);
            assert!(t.get(Some("https://p297.example"), &url(297), &|_| None, 1000).is_some());
        }
        let _ = fs::remove_dir_all(&dir);
    }

    fn scratch(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("lean-net-dc-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        p
    }

    /// Files whose checksums are valid but whose numbers are hostile: nothing may panic, overflow
    /// or allocate by their say-so (a release build aborts on panic, so one such file would crash
    /// every start).
    #[test]
    fn hostile_numbers_behind_valid_checksums() {
        let dir = scratch("hostile");
        let t = DiskTier::open(dir.join("cache"), 9, 1 << 30, 1 << 20, true);
        let mut c = Compressor::new();
        let body = "abc def ".repeat(100);
        let j = job(Some("https://p.example"), "https://a.example/x", body.as_bytes(), "text/css");
        assert!(t.put(&j, &mut c, 1000));
        let hash = t.key_hash(Some("https://p.example"), "https://a.example/x");
        let path = t.path(hash);
        let good = fs::read(&path).unwrap();
        let none = |_: &str| None;

        // Expiry at the end of time: freshness is clamped to a year and nothing overflows.
        let mut p = parse_entry(&good).unwrap();
        p.head.expires = u64::MAX;
        p.head.stored_at = u64::MAX;
        let bytes = write_entry(&p.head, &good[p.body_at..]);
        fs::write(&path, &bytes[..]).unwrap();
        for now in [0, 1000, u64::MAX - 1, u64::MAX] {
            if let Some(h) = t.get(Some("https://p.example"), "https://a.example/x", &none, now) {
                assert!(h.fresh_for.as_secs() <= MAX_FRESH_SECS, "now={now}");
            }
        }
        let mut p = parse_entry(&good).unwrap();
        p.head.expires = u64::MAX;
        p.head.stored_at = 0;
        fs::write(&path, &write_entry(&p.head, &good[p.body_at..])[..]).unwrap();
        let h = t.get(Some("https://p.example"), "https://a.example/x", &none, 1000);
        assert!(h.is_none_or(|h| h.fresh_for.as_secs() <= MAX_FRESH_SECS));

        // A tiny file that claims a gigantic decoded size is refused without allocating it.
        let t = DiskTier::open(dir.join("cache"), 9, 1 << 30, 1 << 20, true);
        assert!(t.put(&j, &mut c, 1000));
        let good = fs::read(&path).unwrap();
        let mut p = parse_entry(&good).unwrap();
        p.head.raw_len = u64::MAX / 2;
        fs::write(&path, &write_entry(&p.head, &good[p.body_at..])[..]).unwrap();
        assert!(t.get(Some("https://p.example"), "https://a.example/x", &none, 1000).is_none());
        let _ = t.refresh(Some("https://p.example"), "https://a.example/x", &asked("\"x\""), &[("etag".into(), "\"y\"".into())], 1000, true);

        // An index whose counter is at the top is rejected, a later insert cannot overflow it.
        let mut idx = Index::default();
        let s = idx.intern("a.example");
        idx.insert(1, Rec { tick: 0, len: 10, expires: u64::MAX, partition: s, site: s });
        idx.tick = u64::MAX;
        assert!(decode_index(&encode_index(&idx, 9), 9).is_none());
        idx.tick = u64::MAX - 2;
        assert!(decode_index(&encode_index(&idx, 9), 9).is_none());
        let mut idx = Index::default();
        idx.intern("a.example");
        idx.insert(1, Rec { tick: u64::MAX, len: u32::MAX, expires: u64::MAX, partition: 999, site: 999 });
        let _ = decode_index(&encode_index(&idx, 9), 9);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn compressible_types() {
        assert!(compressible("text/html") && compressible("application/json") && compressible("image/svg+xml"));
        assert!(!compressible("image/png") && !compressible("font/woff2") && !compressible("video/mp4") && !compressible("application/zip"));
    }
}
