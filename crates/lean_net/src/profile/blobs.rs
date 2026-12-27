//! A generic, size-capped blob store inside the profile directory.
//!
//! Other layers of the browser keep small derived files next to the HTTP cache (V8's code caches
//! are the first). Putting them here gives them what the cache has: private files, atomic
//! replacement, damage tolerance, encryption with the profile's key, hard size caps with
//! least-recently-used eviction, and removal by [`Profile::clear`](crate::Profile::clear).
//!
//! # Layout
//!
//! `blobs/<xx>/<hash>.b`, one file per blob. The name is a salted hash of
//! `(namespace, partition, key)`; none of the three appears in a path. The file is
//!
//! ```text
//! "LNB1" | head_len u32 | CRC-32 of head u32 | head | body
//! head = namespace, partition, key, plain body length, CRC-32 of the plain body
//! ```
//!
//! With a profile key the head and the body are sealed separately (roles `blob-head` and
//! `blob-body`), so the names stay out of the clear and the index scan reads heads only. A reader
//! compares the three names inside the file with the ones it asked for (a hash collision is a
//! miss), checks both checksums, and removes a file that fails them.
//!
//! # Limits and eviction
//!
//! Per namespace three limits count disk space in whole 4 KiB blocks: the largest blob, the bytes of
//! one partition and the bytes of the namespace ([`BlobLimits`]; defaults 8 MiB, 16 MiB, 64 MiB).
//! A `put` that goes over a cap removes the least recently used blobs of that partition, then of
//! that namespace, never the one just written. Recency is kept in memory and, rate limited, in the
//! files' modification times, so it survives a restart approximately. The index of what is there is
//! built from the file heads when it is first needed, not when the profile opens.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::bin::{hash64, Rd, Wr};
use super::fsutil::{atomic_write_mkdir, TMP_PREFIX};
use super::seal::Seal;
use super::site_of_key;

const MAGIC: &[u8; 4] = b"LNB1";
const PREFIX: usize = 12;
const MAX_HEAD: usize = 64 * 1024;
/// Longest namespace, partition or key.
pub const MAX_NAME: usize = 4096;
const BLOCK: u64 = 4096;
/// A hit older than this refreshes the file's modification time (one system call, rarely).
const TOUCH_AFTER: Duration = Duration::from_secs(600);

/// Size caps of one namespace. All three count disk space in 4 KiB blocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlobLimits {
    /// The largest blob taken; a larger `put` fails with [`ProfileError::TooLarge`](crate::ProfileError::TooLarge).
    pub max_blob_bytes: u64,
    /// Space of one partition; the least recently used blobs of it go first.
    pub max_partition_bytes: u64,
    /// Space of the whole namespace.
    pub max_namespace_bytes: u64,
}

impl Default for BlobLimits {
    fn default() -> Self {
        BlobLimits { max_blob_bytes: 8 << 20, max_partition_bytes: 16 << 20, max_namespace_bytes: 64 << 20 }
    }
}

/// What the blob store holds, see [`Profile::blob_usage`](crate::Profile::blob_usage).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BlobUsage {
    /// Number of blobs.
    pub blobs: usize,
    /// Size of the files together.
    pub bytes: u64,
    /// Disk space they occupy in whole 4 KiB blocks (what the limits count).
    pub allocated_bytes: u64,
}

fn alloc(len: u64) -> u64 {
    len.div_ceil(BLOCK) * BLOCK
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn now_nanos() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64)
}

#[derive(Clone, Copy)]
struct Rec {
    ns: u32,
    part: u32,
    len: u64,
    tick: u64,
}

#[derive(Default)]
struct Index {
    map: HashMap<u64, Rec>,
    names: Vec<String>,
    ids: HashMap<String, u32>,
    tick: u64,
}

impl Index {
    fn intern(&mut self, s: &str) -> u32 {
        if let Some(&i) = self.ids.get(s) {
            return i;
        }
        let i = self.names.len() as u32;
        self.names.push(s.to_string());
        self.ids.insert(s.to_string(), i);
        i
    }

    /// Drops names without blobs once they are most of all. Changes the numbers.
    fn forget_names(&mut self) {
        if self.names.len() > 64 && self.names.len() > self.map.len() * 4 {
            super::names::compact(&mut self.names, &mut self.ids, self.map.values_mut().flat_map(|r| [&mut r.ns, &mut r.part]));
        }
    }

    fn next_tick(&mut self) -> u64 {
        self.tick = (self.tick + 1).max(now_nanos());
        self.tick
    }

    fn memory(&self) -> usize {
        self.map.capacity() * (std::mem::size_of::<Rec>() + 16) + self.names.iter().map(|s| s.len() + 56).sum::<usize>()
    }
}

/// What a file's head says.
struct Head {
    ns: String,
    partition: String,
    key: String,
    plain_len: u64,
    body_crc: u32,
}

pub(crate) struct BlobStore {
    pub(super) retirement: std::sync::Once,
    root: PathBuf,
    salt: u64,
    writable: bool,
    seal: Option<Arc<Seal>>,
    limits: Mutex<HashMap<String, BlobLimits>>,
    idx: Mutex<Option<Index>>,
    /// Serialises writers (put, remove, clear, eviction).
    wlock: Mutex<()>,
}

fn encode_head(h: &Head) -> Vec<u8> {
    let mut w = Wr::new();
    w.str(&h.ns);
    w.str(&h.partition);
    w.str(&h.key);
    w.u64(h.plain_len);
    w.u32(h.body_crc);
    w.0
}

fn decode_head(d: &[u8]) -> Option<Head> {
    let mut r = Rd::new(d);
    let (ns, partition, key) = (r.str(MAX_NAME)?, r.str(MAX_NAME)?, r.str(MAX_NAME)?);
    let (plain_len, body_crc) = (r.u64()?, r.u32()?);
    (r.remaining() == 0).then_some(Head { ns, partition, key, plain_len, body_crc })
}

impl BlobStore {
    pub(crate) fn new(dir: &Path, salt: u64, writable: bool, seal: Option<Arc<Seal>>) -> BlobStore {
        BlobStore { retirement: std::sync::Once::new(), root: dir.join("blobs"), salt, writable, seal, limits: Mutex::new(HashMap::new()), idx: Mutex::new(None), wlock: Mutex::new(()) }
    }

    pub(crate) fn set_limits(&self, ns: &str, l: BlobLimits) {
        lock(&self.limits).insert(ns.to_string(), l);
    }

    fn limits_of(&self, ns: &str) -> BlobLimits {
        lock(&self.limits).get(ns).copied().unwrap_or_default()
    }

    fn hash(&self, ns: &str, partition: &str, key: &str) -> u64 {
        hash64(self.salt ^ 0xb10b_b10b, &[ns.as_bytes(), partition.as_bytes(), key.as_bytes()])
    }

    fn path(&self, hash: u64) -> PathBuf {
        self.root.join(format!("{:02x}", hash >> 56)).join(format!("{hash:016x}.b"))
    }

    pub(crate) fn memory_bytes(&self) -> usize {
        lock(&self.idx).as_ref().map_or(0, Index::memory)
    }

    /// Reads the head of a blob file (and the sizes), without its body.
    fn head_of(&self, path: &Path) -> Option<(Head, u64)> {
        let mut f = File::open(path).ok()?;
        let len = f.metadata().ok().filter(|m| m.is_file())?.len();
        let mut pre = [0u8; PREFIX];
        f.read_exact(&mut pre).ok()?;
        if &pre[..4] != MAGIC {
            return None;
        }
        let head_len = u32::from_le_bytes([pre[4], pre[5], pre[6], pre[7]]) as usize;
        let crc = u32::from_le_bytes([pre[8], pre[9], pre[10], pre[11]]);
        if head_len > MAX_HEAD || (PREFIX + head_len) as u64 > len {
            return None;
        }
        let mut raw = vec![0u8; head_len];
        f.read_exact(&mut raw).ok()?;
        if crc32fast::hash(&raw) != crc {
            return None;
        }
        let plain = match &self.seal {
            Some(s) => s.open("blob-head", &raw)?,
            None => raw,
        };
        Some((decode_head(&plain)?, len))
    }

    /// Builds the in-memory index from the files (once). Damaged files and leftovers of interrupted
    /// writes are removed. Call with `wlock` held or from a reader that tolerates a stale index.
    fn index<'a>(&self, g: &'a mut MutexGuard<'_, Option<Index>>) -> &'a mut Index {
        if g.is_none() {
            let mut idx = Index::default();
            if let Ok(shards) = fs::read_dir(&self.root) {
                for shard in shards.flatten() {
                    if !shard.path().is_dir() {
                        continue;
                    }
                    for f in fs::read_dir(shard.path()).into_iter().flatten().flatten() {
                        let path = f.path();
                        let name = f.file_name().to_string_lossy().into_owned();
                        let hash = name.strip_suffix(".b").and_then(|h| u64::from_str_radix(h, 16).ok());
                        let (Some(hash), Some((head, len))) = (hash, self.head_of(&path)) else {
                            if self.writable && (name.starts_with(TMP_PREFIX) || name.ends_with(".b")) {
                                let _ = fs::remove_file(&path);
                            }
                            continue;
                        };
                        if self.hash(&head.ns, &head.partition, &head.key) != hash {
                            if self.writable {
                                let _ = fs::remove_file(&path);
                            }
                            continue;
                        }
                        let tick = f.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos() as u64);
                        let (ns, part) = (idx.intern(&head.ns), idx.intern(&head.partition));
                        idx.tick = idx.tick.max(tick);
                        idx.map.insert(hash, Rec { ns, part, len, tick });
                    }
                }
            }
            **g = Some(idx);
        }
        g.as_mut().expect("index was just built")
    }

    pub(crate) fn get(&self, ns: &str, partition: &str, key: &str) -> Option<Vec<u8>> {
        if ns.len() > MAX_NAME || partition.len() > MAX_NAME || key.len() > MAX_NAME {
            return None;
        }
        let hash = self.hash(ns, partition, key);
        let path = self.path(hash);
        let max = self.limits_of(ns).max_blob_bytes;
        let bad = || {
            if self.writable {
                let _w = lock(&self.wlock);
                if fs::remove_file(&path).is_ok() {
                    let mut g = lock(&self.idx);
                    if let Some(i) = g.as_mut() {
                        i.map.remove(&hash);
                    }
                }
            }
        };
        let mut f = File::open(&path).ok()?;
        let meta = f.metadata().ok().filter(|m| m.is_file())?;
        // The cap may have been lowered since the blob was written: then it is not served.
        if meta.len() > max + MAX_HEAD as u64 + 4096 {
            return None;
        }
        let mut data = Vec::with_capacity(meta.len() as usize);
        if f.by_ref().take(meta.len()).read_to_end(&mut data).is_err() || data.len() < PREFIX || &data[..4] != MAGIC {
            bad();
            return None;
        }
        let head_len = u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize;
        let crc = u32::from_le_bytes([data[8], data[9], data[10], data[11]]);
        let verified = (|| {
            let raw = data.get(PREFIX..PREFIX.checked_add(head_len)?)?;
            if head_len > MAX_HEAD || crc32fast::hash(raw) != crc {
                return None;
            }
            let plain = match &self.seal {
                Some(s) => s.open("blob-head", raw)?,
                None => raw.to_vec(),
            };
            let head = decode_head(&plain)?;
            if head.ns != ns || head.partition != partition || head.key != key {
                return Some(Err(())); // a collision, not damage
            }
            let stored = &data[PREFIX + head_len..];
            let body = match &self.seal {
                Some(s) => s.open("blob-body", stored)?,
                None => stored.to_vec(),
            };
            (body.len() as u64 == head.plain_len && crc32fast::hash(&body) == head.body_crc).then_some(Ok(body))
        })();
        match verified {
            Some(Ok(body)) if body.len() as u64 <= max => {
                drop(data);
                if self.writable {
                    self.touch(hash, &path, meta.modified().ok());
                }
                Some(body)
            }
            Some(Ok(_)) | Some(Err(())) => None,
            None => {
                bad();
                None
            }
        }
    }

    fn touch(&self, hash: u64, path: &Path, mtime: Option<SystemTime>) {
        {
            let mut g = lock(&self.idx);
            if let Some(i) = g.as_mut() {
                let t = i.next_tick();
                if let Some(r) = i.map.get_mut(&hash) {
                    r.tick = t;
                }
            }
        }
        if mtime.is_none_or(|m| m.elapsed().is_ok_and(|e| e > TOUCH_AFTER)) {
            let _ = File::options().append(true).open(path).and_then(|f| f.set_modified(SystemTime::now()));
        }
    }

    pub(crate) fn put(&self, ns: &str, partition: &str, key: &str, bytes: &[u8]) -> Result<(), PutError> {
        if !self.writable {
            return Err(PutError::ReadOnly);
        }
        if ns.is_empty() || key.is_empty() || ns.len() > MAX_NAME || partition.len() > MAX_NAME || key.len() > MAX_NAME {
            return Err(PutError::Name);
        }
        let limits = self.limits_of(ns);
        if bytes.len() as u64 > limits.max_blob_bytes {
            return Err(PutError::TooLarge);
        }
        let head = encode_head(&Head { ns: ns.into(), partition: partition.into(), key: key.into(), plain_len: bytes.len() as u64, body_crc: crc32fast::hash(bytes) });
        let (head, body) = match &self.seal {
            Some(s) => (s.seal("blob-head", &head), s.seal("blob-body", bytes)),
            None => (head, bytes.to_vec()),
        };
        let mut file = Vec::with_capacity(PREFIX + head.len() + body.len());
        file.extend_from_slice(MAGIC);
        file.extend_from_slice(&(head.len() as u32).to_le_bytes());
        file.extend_from_slice(&crc32fast::hash(&head).to_le_bytes());
        file.extend_from_slice(&head);
        file.extend_from_slice(&body);
        let hash = self.hash(ns, partition, key);
        let _w = lock(&self.wlock);
        let mut g = lock(&self.idx);
        let idx = self.index(&mut g);
        atomic_write_mkdir(&self.path(hash), &file, false).map_err(PutError::Io)?;
        let (n, p) = (idx.intern(ns), idx.intern(partition));
        let tick = idx.next_tick();
        idx.map.insert(hash, Rec { ns: n, part: p, len: file.len() as u64, tick });
        // Make room: first within the partition, then within the namespace.
        for scope in [Some(p), None] {
            let cap = if scope.is_some() { limits.max_partition_bytes } else { limits.max_namespace_bytes };
            loop {
                let used: u64 = idx.map.values().filter(|r| r.ns == n && scope.is_none_or(|s| r.part == s)).map(|r| alloc(r.len)).sum();
                if used <= cap {
                    break;
                }
                let victim = idx.map.iter().filter(|(h, r)| r.ns == n && scope.is_none_or(|s| r.part == s) && **h != hash).min_by_key(|(_, r)| r.tick).map(|(h, _)| *h);
                match victim {
                    Some(v) => {
                        idx.map.remove(&v);
                        let _ = fs::remove_file(self.path(v));
                    }
                    None => break,
                }
            }
        }
        idx.forget_names();
        Ok(())
    }

    pub(crate) fn remove(&self, ns: &str, partition: &str, key: &str) -> bool {
        if !self.writable {
            return false;
        }
        let hash = self.hash(ns, partition, key);
        let _w = lock(&self.wlock);
        let mut g = lock(&self.idx);
        self.index(&mut g).map.remove(&hash);
        fs::remove_file(self.path(hash)).is_ok()
    }

    // Do not build the index or hold up other writers for a whole scan.
    pub(super) fn retire(&self, namespace: &str) {
        self.retire_batch(namespace, 65_536);
    }

    fn retire_batch(&self, namespace: &str, mut left: usize) {
        let marker = self.root.join(format!(".retired-{:016x}", self.hash(namespace, "", "")));
        if !self.root.symlink_metadata().is_ok_and(|m| m.is_dir()) || marker.exists() {
            return;
        }
        let cursor = marker.with_extension("next");
        let start = cursor.symlink_metadata().ok().filter(|m| m.is_file())
            .and_then(|_| super::fsutil::read_capped(&cursor, 1))
            .and_then(|v| v.first().copied()).unwrap_or(0);
        // Finish the shard we start. Directory order need not survive a
        // deletion or restart, and a single large shard must make progress.
        let mut complete = true;
        for shard in start..=u8::MAX {
            if left == 0 {
                if complete {
                    let _ = super::fsutil::atomic_write(&cursor, &[shard], false);
                }
                return;
            }
            let dir = self.root.join(format!("{shard:02x}"));
            match dir.symlink_metadata() {
                Ok(m) if m.is_dir() => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                _ => return,
            }
            let Ok(entries) = fs::read_dir(dir) else { return };
            for entry in entries {
                left = left.saturating_sub(1);
                let Ok(entry) = entry else { return };
                let path = entry.path();
                if path.extension().is_none_or(|e| e != "b") || !entry.file_type().is_ok_and(|t| t.is_file()) {
                    continue;
                }
                // Damaged files cannot be attributed to this namespace.
                let Some((head, _)) = self.head_of(&path) else { continue };
                if head.ns != namespace {
                    continue;
                }
                let hash = self.hash(namespace, &head.partition, &head.key);
                let _w = lock(&self.wlock);
                if self.path(hash) == path && self.head_of(&path).is_some_and(|(h, _)| h.ns == namespace) {
                    if fs::remove_file(path).is_err() {
                        complete = false;
                    } else if let Some(idx) = lock(&self.idx).as_mut() {
                        idx.map.remove(&hash);
                        idx.forget_names();
                    }
                }
            }
        }
        if complete && File::create_new(marker).is_ok() {
            let _ = fs::remove_file(cursor);
        }
    }

    /// Removes every blob of a partition within a namespace; returns how many.
    pub(crate) fn remove_partition(&self, ns: &str, partition: &str) -> usize {
        self.remove_where(|n, p| n == ns && p == partition)
    }

    /// Removes the blobs whose partition belongs to `site` (see `site_of_key`), or all of them.
    pub(crate) fn clear(&self, site: Option<&str>) {
        if !self.writable {
            return;
        }
        match site {
            None => {
                let _w = lock(&self.wlock);
                *lock(&self.idx) = Some(Index::default());
                let _ = fs::remove_dir_all(&self.root);
            }
            Some(s) => {
                let want = site_of_key(s);
                self.remove_where(|_, p| site_of_key(p) == want);
            }
        }
    }

    fn remove_where(&self, mut pred: impl FnMut(&str, &str) -> bool) -> usize {
        if !self.writable {
            return 0;
        }
        let _w = lock(&self.wlock);
        let mut g = lock(&self.idx);
        let idx = self.index(&mut g);
        let victims: Vec<u64> = idx.map.iter().filter(|(_, r)| pred(&idx.names[r.ns as usize], &idx.names[r.part as usize])).map(|(h, _)| *h).collect();
        for h in &victims {
            idx.map.remove(h);
            let _ = fs::remove_file(self.path(*h));
        }
        idx.forget_names();
        victims.len()
    }

    pub(crate) fn usage(&self, ns: Option<&str>) -> BlobUsage {
        let mut g = lock(&self.idx);
        let idx = self.index(&mut g);
        let mut u = BlobUsage::default();
        for r in idx.map.values().filter(|r| ns.is_none_or(|n| idx.names[r.ns as usize] == n)) {
            u.blobs += 1;
            u.bytes += r.len;
            u.allocated_bytes += alloc(r.len);
        }
        u
    }
}

#[derive(Debug)]
pub(crate) enum PutError {
    ReadOnly,
    Name,
    TooLarge,
    Io(std::io::Error),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retirement_resumes_after_a_shard_with_bad_heads() {
        let dir = std::env::temp_dir().join(format!("lean-net-retire-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let store = || BlobStore::new(&dir, 42, true, None);
        let b = store();
        let key = (0..100).map(|i| i.to_string()).find(|k| (1..255).contains(&(b.hash("old", "", k) >> 56))).unwrap();
        b.put("old", "", &key, b"x").unwrap();
        atomic_write_mkdir(&b.root.join("00/bad.b"), b"bad", false).unwrap();
        b.retire_batch("old", 1);
        assert!(b.get("old", "", &key).is_some());
        store().retire_batch("old", 1);
        assert!(b.get("old", "", &key).is_none());
        atomic_write_mkdir(&b.root.join("ff/bad.b"), b"bad", false).unwrap();
        store().retire("old");
        b.put("old", "", &key, b"later").unwrap();
        store().retire("old");
        assert!(b.get("old", "", &key).is_some());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn names_of_removed_blobs_are_forgotten() {
        let mut idx = Index::default();
        for i in 0..1000u64 {
            let (ns, part) = (idx.intern("ns"), idx.intern(&format!("p{i}")));
            idx.map.insert(i % 5, Rec { ns, part, len: 1, tick: i });
            idx.forget_names();
        }
        assert!(idx.names.len() <= 65 && idx.names.len() == idx.ids.len());
        let r = idx.map[&4];
        assert_eq!((&*idx.names[r.ns as usize], &*idx.names[r.part as usize]), ("ns", "p999"));
    }
}
