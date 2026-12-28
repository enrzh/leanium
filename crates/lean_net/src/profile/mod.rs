//! A profile: Leanium's persistent state on disk (or, ephemeral, nothing on disk).
//!
//! ```no_run
//! use lean_net::{Client, ClientConfig, Profile};
//! let profile = Profile::open("/home/me/.leanium/profile").unwrap();
//! let client = Client::new(ClientConfig {
//!     profile: Some(profile.clone()),
//!     cookie_jar: Some(profile.cookie_jar()),
//!     ..ClientConfig::default()
//! });
//! // ... browse ...
//! profile.flush(); // before the process ends: `panic = "abort"` and `exit` skip `Drop`
//! ```
//!
//! # Using it from a shell
//!
//! 1. `let profile = Profile::open(dir)?;` and look at [`Profile::mode`]: it is
//!    [`ProfileMode::ReadOnly`] when another process holds the profile (nothing will be saved).
//!    Private windows use [`Profile::ephemeral`].
//! 2. Pass `profile: Some(profile.clone())` and `cookie_jar: Some(profile.cookie_jar())` in
//!    [`ClientConfig`](crate::ClientConfig). The disk tier works with `cache_budget_bytes: 0`
//!    too (then every hit comes from disk).
//! 3. Set [`Request::cache_partition`](crate::Request::cache_partition) to the top-level site on
//!    every request, or all sites share one partition.
//! 4. Clear with `Client::clear_data(what, site)` (memory tier and profile), not
//!    [`Profile::clear`] alone. Call [`Profile::flush`] before the process ends.
//!
//! HSTS is on in every `Client` (also without a profile, in memory): an `http://` request to a
//! known host is sent as `https://`, and `final_url` shows it without any redirect.
//!
//! # Why files and not SQLite
//!
//! One checksummed file per cache entry and a compact index give crash safety by construction (a
//! torn file fails its CRC and is dropped; the index can always be rebuilt from the files) and
//! need no new native dependency, no query language and no second durability model. SQLite was
//! not measured and not needed: the cache needs lookups by one key and LRU, nothing else.
//!
//! # What is stored
//!
//!
//! | file | content | written |
//! |---|---|---|
//! | `layout` | format version and the per-profile secret salt | once |
//! | `lock` | the exclusive lock (`flock`) | never |
//! | `cache/` | disk tier of the HTTP cache: entry files, `index` snapshot and `journal` (see `diskcache.rs`) | by a background thread, no fsync |
//! | `blobs/` | blob store for other layers (V8 code caches): size-capped, LRU, see `blobs.rs` | on `blob_put`, no fsync |
//! | `cookies` | cookies **with an expiry**; session cookies are never written | 2 s after a change, fsync |
//! | `hsts` | HSTS hosts | 2 s after a change, fsync |
//! | `protocols` | remembered protocol (h2 or HTTP/1.1) per origin | 2 s after a change, no fsync |
//!
//! Directories are `0700`, files `0600`. Files are replaced atomically (temporary file in the
//! same directory, then rename), so a crash leaves the old or the new file. Every file ends in or
//! carries a CRC-32; a file that fails it is treated as empty (the cache: the entry is dropped).
//! Without [`Profile::open_with_key`] nothing here is encrypted: the cookie file holds session tokens
//! in the clear and relies on the file permissions and the disk's own encryption. With a key every
//! file except `layout` and `lock` is sealed ([`Profile::is_encrypted`]). Keychain integration is
//! future work.
//!
//! # Two processes
//!
//! The first process to open a profile takes an exclusive `flock` on `lock` (released by the OS
//! when the process dies) and has [`ProfileMode::ReadWrite`]. A second process gets
//! [`ProfileMode::ReadOnly`] by default ([`OnLocked::ReadOnly`]): it reads cookies, HSTS and
//! the cache as they were when it opened, writes nothing and repairs nothing (cookies it receives
//! live in memory only). With [`OnLocked::Fail`] it gets [`ProfileError::Locked`] instead. Two
//! `Profile` values of one process on the same path follow the same rule. The lock needs a local
//! file system with working `flock`.
//!
//! # Shutdown
//!
//! Dropping the last clone of a `Profile` writes everything pending and removes the cache's open
//! marker. Call [`Profile::flush`] before exiting in any other way: after a crash the cache
//! reconciles itself at the next start (entries written since the last index write are adopted
//! from their files, damaged ones dropped), and cookies changed in the last two seconds are lost.
//!
//! `flush` and the drop write without `fsync` (about 1 ms with 15,000 cache entries, where the
//! index used to be rewritten and the cookie and HSTS files synced for 20 to 90 ms) and append
//! the cache index changes to a journal. A power failure, as against a process crash, can lose
//! the last of them; the files are checksummed, so a lost write is whole and found, and the
//! cache reconciles. [`Profile::flush_within`] stops starting stores after a budget (the exit
//! path: about 50 ms) and [`Profile::flush_durable`] syncs everything, as before.

pub(crate) mod bin;
pub(crate) mod blobs;
pub(crate) mod diskcache;
pub(crate) mod fsutil;
pub(crate) mod hsts;
mod names;
mod own;
pub(crate) mod seal;
mod secrets;
pub(crate) mod small;

use std::fmt;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use lean_mem::Compressor;
use url::Url;

use bin::unix_now;
use diskcache::{DiskHit, DiskTier, Persist, StoreJob};
use fsutil::{atomic_write_mkdir, create_private_dir, open_private_rw, read_capped, tighten_dir, TMP_PREFIX};
use hsts::HstsStore;
use small::{ProtoKind, ProtoStore, ALT_TTL_MAX_SECS};

pub use blobs::{BlobLimits, BlobUsage};
pub(crate) use diskcache::{site_of_key, site_of_url};
pub(crate) use small::ProtoKind as ProtocolKind;

use crate::body::Stored;
use crate::cache::Validators;
use crate::{AddressSpace, MemoryCookieJar};

const LAYOUT_VERSION: u32 = 1;
const COOKIES_FILE: &str = "cookies";
const HSTS_FILE: &str = "hsts";
const PROTOS_FILE: &str = "protocols";
const SMALL_FILE_MAX: u64 = 64 << 20;
/// How long an HTTP/1.1 verdict is kept, as in memory (`h2conn::H1_VERDICT_TTL`).
pub(crate) const H1_TTL_SECS: u64 = 24 * 60 * 60;
/// How long an HTTP/2 verdict is kept on disk.
pub(crate) const H2_TTL_SECS: u64 = 7 * 86_400;

/// Whether a profile may write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileMode {
    /// Holds the lock; reads and writes.
    ReadWrite,
    /// Another process holds the lock: reads what was there at open, writes nothing.
    ReadOnly,
    /// No directory: everything lives in memory and is gone with the process (private browsing).
    Ephemeral,
}

/// What [`Profile::open_with`] does when another process holds the profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OnLocked {
    /// Open read-only (default).
    #[default]
    ReadOnly,
    /// Fail with [`ProfileError::Locked`].
    Fail,
}

/// What [`Profile::clear`] removes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClearWhat {
    /// The disk tier of the HTTP cache.
    Cache,
    /// All cookies, session cookies included.
    Cookies,
    /// HSTS hosts.
    Hsts,
    /// Everything above and the remembered protocols.
    All,
}

/// Limits and timings of a profile.
#[derive(Debug, Clone)]
pub struct ProfileOptions {
    /// Disk cache budget in bytes of disk space (small files count as whole 4 KiB blocks).
    /// Default 256 MiB; 0 turns the disk cache off.
    pub cache_budget_bytes: u64,
    /// Largest decoded body stored. Default 8 MiB.
    pub max_entry_bytes: usize,
    /// Cookies kept in total. Default 5000. (At most 50 per registrable domain.)
    pub max_cookies: usize,
    /// Byte budget of the cookie jar. Default 2 MiB.
    pub cookie_budget_bytes: usize,
    /// HSTS hosts kept. Default 4096.
    pub max_hsts_hosts: usize,
    /// Wait between a change to cookies, HSTS or protocols and writing them, so that bursts
    /// become one write. Default 2 s. The cache index is written at most every five times this.
    pub debounce: Duration,
    /// Bytes of cache writes that may wait for the writer thread; more are dropped. Default 16 MiB.
    pub max_pending_bytes: usize,
    /// Also store responses from loopback and private-network addresses. Default off: pages of
    /// the user's router, NAS or development server stay out of the disk cache.
    pub cache_private_networks: bool,
    /// When another process holds the profile. Default read-only.
    pub on_locked: OnLocked,
}

impl Default for ProfileOptions {
    fn default() -> Self {
        ProfileOptions {
            cache_budget_bytes: 256 << 20,
            max_entry_bytes: 8 << 20,
            max_cookies: 5000,
            cookie_budget_bytes: 2 << 20,
            max_hsts_hosts: 4096,
            debounce: Duration::from_secs(2),
            max_pending_bytes: 16 << 20,
            cache_private_networks: false,
            on_locked: OnLocked::ReadOnly,
        }
    }
}

/// Why a profile could not be opened or changed.
#[derive(Debug)]
#[non_exhaustive]
pub enum ProfileError {
    /// A file operation failed.
    Io(io::Error),
    /// Another process holds the profile and [`OnLocked::Fail`] was asked for.
    Locked,
    /// The profile was written by a newer version of this format.
    UnsupportedLayout(u32),
    /// The profile is read-only (another process holds it) or ephemeral (nothing is kept).
    ReadOnly,
    /// A blob is larger than its namespace allows ([`BlobLimits::max_blob_bytes`]).
    TooLarge,
    /// A blob namespace or key is empty or longer than 4096 bytes.
    BadName,
}

impl fmt::Display for ProfileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProfileError::Io(e) => write!(f, "profile: {e}"),
            ProfileError::Locked => f.write_str("profile is in use by another process"),
            ProfileError::UnsupportedLayout(v) => write!(f, "profile layout version {v} is newer than this build understands ({LAYOUT_VERSION})"),
            ProfileError::ReadOnly => f.write_str("profile is read-only"),
            ProfileError::TooLarge => f.write_str("blob larger than its namespace allows"),
            ProfileError::BadName => f.write_str("blob namespace or key is empty or too long"),
        }
    }
}

impl std::error::Error for ProfileError {}

impl From<io::Error> for ProfileError {
    fn from(e: io::Error) -> Self {
        ProfileError::Io(e)
    }
}

/// Bytes on disk, by kind.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DiskUsage {
    /// Entries in the disk cache.
    pub cache_entries: usize,
    /// Size of the cache files together.
    pub cache_bytes: u64,
    /// Disk space the cache files occupy, counting whole 4 KiB blocks. This is what the budget limits.
    pub cache_allocated_bytes: u64,
    /// Size of the cookie file.
    pub cookies_bytes: u64,
    /// Size of the HSTS file.
    pub hsts_bytes: u64,
    /// Everything else: cache index, protocol file, layout.
    pub other_bytes: u64,
    /// Blobs in the blob store ([`Profile::blob_put`]).
    pub blob_entries: usize,
    /// Size of the blob files together.
    pub blob_bytes: u64,
}

impl DiskUsage {
    /// All files together (`cache_bytes` + the small files).
    pub fn total_bytes(&self) -> u64 {
        self.cache_bytes + self.cookies_bytes + self.hsts_bytes + self.other_bytes + self.blob_bytes
    }
}

/// Counters since the profile was opened.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProfileStats {
    /// Requests answered from the disk tier.
    pub disk_hits: u64,
    /// Lookups that found nothing usable on disk.
    pub disk_misses: u64,
    /// Entries written.
    pub disk_stores: u64,
    /// Entries refused (too large, no space, write error, read-only).
    pub disk_rejected: u64,
    /// Entries evicted for the byte budget.
    pub disk_evictions: u64,
    /// Entries dropped because a checksum failed.
    pub disk_corrupt: u64,
    /// Writes dropped because too many were waiting.
    pub dropped_writes: u64,
    /// http URLs upgraded to https by HSTS.
    pub hsts_upgrades: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Cookies,
    Hsts,
    Protos,
}

enum Job {
    Retire(&'static str),
    Store(Box<StoreJob>),
    Refresh { partition: Option<String>, url: String, asked: Validators, not_modified: Vec<(String, String)> },
    Dirty(Kind),
    /// Everything pending is written (the cache index too); `true`: and made durable (fsync).
    Flush(Sender<()>, bool),
    Shutdown,
}

struct State {
    dir: Option<PathBuf>,
    mode: ProfileMode,
    opts: ProfileOptions,
    _lock: Option<File>,
    disk: Option<DiskTier>,
    blobs: Option<blobs::BlobStore>,
    jar: Arc<MemoryCookieJar>,
    hsts: Mutex<HstsStore>,
    protos: Mutex<ProtoStore>,
    tx: Mutex<Option<Sender<Job>>>,
    pending: AtomicUsize,
    dropped: AtomicU64,
    upgrades: AtomicU64,
    seal: Option<std::sync::Arc<seal::Seal>>,
    /// The one for the passwords, see `secrets.rs`.
    secrets: Option<Box<seal::Seal>>,
    /// While a bounded flush is under way: cache writes that the writer thread has not started by
    /// then are dropped instead of written.
    store_deadline: Mutex<Option<Instant>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

struct Handle {
    st: Arc<State>,
    th: Mutex<Option<JoinHandle<()>>>,
    /// See [`Profile::companion`].
    kin: Mutex<Vec<Arc<dyn std::any::Any + Send + Sync>>>,
}

impl Drop for Handle {
    fn drop(&mut self) {
        let tx = lock(&self.st.tx).take();
        if let Some(tx) = tx {
            let _ = tx.send(Job::Shutdown);
        }
        if let Some(h) = lock(&self.th).take() {
            let _ = h.join();
        }
    }
}

/// Persistent browser state. Cloning is cheap (shared handle); the state is written when the
/// last clone is dropped or on [`flush`](Self::flush). See the [module](self) documentation.
#[derive(Clone)]
pub struct Profile {
    h: Arc<Handle>,
}

/// See [`Profile::downgrade`].
#[derive(Clone)]
pub(crate) struct WeakProfile(std::sync::Weak<Handle>);

impl WeakProfile {
    pub(crate) fn upgrade(&self) -> Option<Profile> {
        self.0.upgrade().map(|h| Profile { h })
    }
}

impl fmt::Debug for Profile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Profile").field("mode", &self.h.st.mode).field("dir", &self.h.st.dir).finish()
    }
}

fn parse_layout(text: &str) -> Result<Option<u64>, u32> {
    let mut lines = text.lines();
    let Some(v) = lines.next().and_then(|l| l.strip_prefix("leanium-profile ")).and_then(|v| v.trim().parse::<u32>().ok()) else { return Ok(None) };
    if v > LAYOUT_VERSION {
        return Err(v);
    }
    Ok(lines.next().and_then(|l| l.strip_prefix("salt ")).and_then(|s| u64::from_str_radix(s.trim(), 16).ok()))
}

fn random_salt() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u64(unix_now());
    h.write_u32(std::process::id());
    let a = h.finish();
    let mut h2 = std::collections::hash_map::RandomState::new().build_hasher();
    h2.write_u64(a);
    a ^ h2.finish().rotate_left(17)
}

impl Profile {
    /// Opens (creating if needed) the profile in `path` with default options.
    pub fn open(path: impl AsRef<Path>) -> Result<Profile, ProfileError> {
        Self::open_with(path, ProfileOptions::default())
    }

    /// Opens a profile with explicit options.
    pub fn open_with(path: impl AsRef<Path>, opts: ProfileOptions) -> Result<Profile, ProfileError> {
        Self::open_inner(path.as_ref(), opts, None, None)
    }

    /// Opens a profile whose cookie, HSTS, protocol, cache-entry and cache-index files are
    /// encrypted and authenticated with `key` (ChaCha20-Poly1305, a fresh nonce for every file
    /// write, the kind of file bound in as associated data). The key is the caller's to keep: it
    /// comes from wherever the embedder stores secrets (nothing here touches a keychain) and a
    /// profile should always be opened with the same one.
    ///
    /// What stays readable: file names (hashes of the cache keys, salted per profile), file
    /// sizes and times, the `layout` and `lock` files. A missing or incorrect key fails the open
    /// before recovery. Once verified, individual damaged files still read as empty.
    ///
    /// Cost (measured, release build, loaded machine): about 0.5 GB/s for the portable cipher, that
    /// is 2 us for a 512-byte file, 14 us for an 8 KiB cache entry, 0.45 ms for 256 KiB; each file
    /// grows by 32 bytes. Entries are read whole to find their head when
    /// the cache is reconciled after a crash (plaintext profiles read only the first bytes).
    pub fn open_with_key(path: impl AsRef<Path>, opts: ProfileOptions, key: [u8; 32]) -> Result<Profile, ProfileError> {
        let secrets = secrets::seal_of(&key).map(Box::new);
        Self::open_inner(path.as_ref(), opts, Some(std::sync::Arc::new(seal::Seal::new(&key))), secrets)
    }

    fn open_inner(path: &Path, opts: ProfileOptions, seal: Option<std::sync::Arc<seal::Seal>>, secrets: Option<Box<seal::Seal>>) -> Result<Profile, ProfileError> {
        let dir = path.to_path_buf();
        create_private_dir(&dir)?;
        let lock_path = dir.join("lock");
        if !lock_path.try_exists()? {
            // A restored copy may lack even the lock. Check before creating it,
            // then again under the lock in case another writer got there first.
            seal::verify(&dir, seal.as_deref(), secrets.as_deref())?;
        }
        let lock_file = open_private_rw(&lock_path)?;
        let mode = match lock_file.try_lock() {
            Ok(()) => ProfileMode::ReadWrite,
            Err(std::fs::TryLockError::WouldBlock) => match opts.on_locked {
                OnLocked::ReadOnly => ProfileMode::ReadOnly,
                OnLocked::Fail => return Err(ProfileError::Locked),
            },
            Err(std::fs::TryLockError::Error(e)) => return Err(e.into()),
        };
        let writable = mode == ProfileMode::ReadWrite;
        let checked = seal::verify(&dir, seal.as_deref(), secrets.as_deref())?;
        let layout_path = dir.join("layout");
        let existing = read_capped(&layout_path, 4096).map(|d| parse_layout(&String::from_utf8_lossy(&d))).transpose().map_err(ProfileError::UnsupportedLayout)?.flatten();
        tighten_dir(&dir);
        if writable {
            use io::Write;
            if let Some(key) = seal.as_deref().filter(|_| !checked) {
                seal::remember(&dir, key)?;
            }
            let _ = lock_file.set_len(0);
            let _ = writeln!(&lock_file, "{}", std::process::id());
        }
        // Layout and salt.
        let mut wipe_cache = false;
        let salt = match existing {
            Some(s) => s,
            None => {
                // New profile, or a layout file this build cannot read: start the cache afresh.
                let s = random_salt();
                if writable {
                    let text = format!("leanium-profile {LAYOUT_VERSION}\nsalt {s:016x}\n");
                    atomic_write_mkdir(&layout_path, text.as_bytes(), true)?;
                    wipe_cache = true;
                }
                s
            }
        };
        if writable {
            if wipe_cache {
                let _ = fs::remove_dir_all(dir.join("cache"));
                let _ = fs::remove_dir_all(dir.join("blobs"));
            }
            if let Ok(rd) = fs::read_dir(&dir) {
                for f in rd.flatten() {
                    if f.file_name().to_string_lossy().starts_with(TMP_PREFIX) {
                        let _ = fs::remove_file(f.path());
                    }
                }
            }
        }
        let blobs = Some(blobs::BlobStore::new(&dir, salt, writable, seal.clone()));
        let disk = (opts.cache_budget_bytes > 0).then(|| DiskTier::open_keyed(dir.join("cache"), salt, opts.cache_budget_bytes, opts.max_entry_bytes, writable, seal.clone()));
        let now = unix_now();
        let read_small = |name: &str| read_capped(&dir.join(name), SMALL_FILE_MAX).and_then(|d| match &seal {
            Some(sl) => sl.open(name, &d),
            None => Some(d),
        });
        let hsts = read_small(HSTS_FILE).map_or_else(|| HstsStore::new(opts.max_hsts_hosts), |d| HstsStore::decode(&d, opts.max_hsts_hosts, now));
        let protos = read_small(PROTOS_FILE).map_or_else(ProtoStore::default, |d| ProtoStore::decode(&d, now));
        let (tx, rx) = mpsc::channel::<Job>();
        let hook_tx = Mutex::new(tx.clone());
        let hook: crate::cookies::ChangeHook = if writable {
            Arc::new(move || {
                let _ = lock(&hook_tx).send(Job::Dirty(Kind::Cookies));
            })
        } else {
            Arc::new(|| {})
        };
        let jar = Arc::new(MemoryCookieJar::persistent(opts.cookie_budget_bytes, opts.max_cookies, hook));
        if let Some(d) = read_small(COOKIES_FILE) {
            jar.load_bulk(small::decode_cookies(&d, opts.max_cookies), SystemTime::now());
        }
        let st = Arc::new(State {
            dir: Some(dir),
            mode,
            opts,
            _lock: Some(lock_file),
            disk,
            blobs,
            jar,
            hsts: Mutex::new(hsts),
            protos: Mutex::new(protos),
            tx: Mutex::new(writable.then_some(tx)),
            pending: AtomicUsize::new(0),
            dropped: AtomicU64::new(0),
            upgrades: AtomicU64::new(0),
            seal,
            secrets,
            store_deadline: Mutex::new(None),
        });
        let th = if writable {
            let st2 = st.clone();
            std::thread::Builder::new().name("lean-profile-io".into()).stack_size(512 * 1024).spawn(move || writer(st2, rx)).ok()
        } else {
            None
        };
        if writable && th.is_none() {
            *lock(&st.tx) = None;
        }
        Ok(Profile { h: Arc::new(Handle { st, th: Mutex::new(th), kin: Mutex::default() }) })
    }

    /// A profile that lives in memory only: nothing is read from or written to disk, HSTS and
    /// cookies last until the last clone is dropped. For private windows and tests.
    pub fn ephemeral() -> Profile {
        let opts = ProfileOptions::default();
        let jar = Arc::new(MemoryCookieJar::persistent(opts.cookie_budget_bytes, opts.max_cookies, Arc::new(|| {})));
        let st = Arc::new(State {
            dir: None,
            mode: ProfileMode::Ephemeral,
            hsts: Mutex::new(HstsStore::new(opts.max_hsts_hosts)),
            protos: Mutex::new(ProtoStore::default()),
            opts,
            _lock: None,
            disk: None,
            blobs: None,
            jar,
            tx: Mutex::new(None),
            pending: AtomicUsize::new(0),
            dropped: AtomicU64::new(0),
            upgrades: AtomicU64::new(0),
            seal: None,
            secrets: None,
            store_deadline: Mutex::new(None),
        });
        Profile { h: Arc::new(Handle { st, th: Mutex::new(None), kin: Mutex::default() }) }
    }

    fn st(&self) -> &State {
        &self.h.st
    }

    /// What another crate keeps for as long as this profile is open, one of each type:
    /// what `make` gives the first time. It is dropped with the last clone, so it must not have
    /// one itself, and `make` must not ask for another companion.
    pub fn companion<T: std::any::Any + Send + Sync>(&self, make: impl FnOnce() -> T) -> Arc<T> {
        let mut all = lock(&self.h.kin);
        if let Some(found) = all.iter().find_map(|one| one.clone().downcast::<T>().ok()) {
            return found;
        }
        let new = Arc::new(make());
        all.push(new.clone());
        new
    }

    /// The [`companion`](Self::companion) of a type, if there is one.
    pub fn known_companion<T: std::any::Any + Send + Sync>(&self) -> Option<Arc<T>> {
        lock(&self.h.kin).iter().find_map(|one| one.clone().downcast::<T>().ok())
    }

    /// A reference that does not keep the profile open (for callbacks stored inside long-lived
    /// objects such as the connection layer, which must not delay the final write and the
    /// release of the lock).
    pub(crate) fn downgrade(&self) -> WeakProfile {
        WeakProfile(Arc::downgrade(&self.h))
    }

    /// Whether this profile writes.
    pub fn mode(&self) -> ProfileMode {
        self.st().mode
    }

    /// Whether the profile's files are encrypted ([`Profile::open_with_key`]).
    pub fn is_encrypted(&self) -> bool {
        self.st().seal.is_some()
    }

    /// The profile directory (`None` when ephemeral).
    pub fn path(&self) -> Option<&Path> {
        self.st().dir.as_deref()
    }

    /// The cookie jar of this profile, loaded from disk. Plug it in with
    /// `ClientConfig::cookie_jar`. Same type and semantics as [`MemoryCookieJar::new`] (so
    /// `document.cookie` helpers keep working); additionally, changes to cookies that have an
    /// expiry are written to disk within [`ProfileOptions::debounce`], and session cookies stay
    /// in memory. In an ephemeral or read-only profile nothing is written.
    pub fn cookie_jar(&self) -> Arc<MemoryCookieJar> {
        self.st().jar.clone()
    }

    /// Writes everything pending (queued cache entries, cookies, HSTS, protocols, the cache index)
    /// to the files and returns when that is done. Call it before the process exits.
    ///
    /// The files are complete and in place when this returns, so they survive the end of the
    /// process, but they are not forced to the device (no `fsync`): that is what made a flush cost
    /// tens of milliseconds, and seconds when the disk was busy. A power failure within the next
    /// seconds can lose what this call wrote; every file carries a checksum, so what is lost is lost
    /// whole and the profile stays valid. The background writer, which writes a cookie or HSTS
    /// change two seconds after it happened, does `fsync`. Use [`flush_durable`](Self::flush_durable)
    /// to wait for the device as well.
    ///
    /// Cost: the cache writes still queued, then the files that changed (the cache index only as
    /// a few bytes appended to its journal). For an upper bound, use [`flush_within`](Self::flush_within).
    pub fn flush(&self) {
        self.flush_inner(None, false);
    }

    /// Like [`flush`](Self::flush) and forces the files to the device (`fsync` of cookies, HSTS and
    /// their directory), whatever that costs.
    pub fn flush_durable(&self) {
        self.flush_inner(None, true);
    }

    /// [`flush`](Self::flush) with an upper bound for the exit path: cache writes that the writer
    /// has not started after `budget` are dropped (the cache is only a cache; they are counted in
    /// [`ProfileStats::dropped_writes`]), the small files and the index journal are always written.
    /// Returns whether everything pending was written (`false`: some cache writes were dropped, or
    /// the writer did not answer within `budget` plus 250 ms). Typical cost with nothing queued is
    /// about a millisecond.
    pub fn flush_within(&self, budget: Duration) -> bool {
        self.flush_inner(Some(budget), false)
    }

    fn flush_inner(&self, budget: Option<Duration>, durable: bool) -> bool {
        let st = self.st();
        let tx = lock(&st.tx).clone();
        let Some(tx) = tx else { return true };
        let dropped_before = st.dropped.load(Ordering::Relaxed);
        if let Some(b) = budget {
            *lock(&st.store_deadline) = Some(Instant::now() + b);
        }
        let (ack_tx, ack_rx) = mpsc::channel();
        let sent = tx.send(Job::Flush(ack_tx, durable)).is_ok();
        let wait = budget.map_or(Duration::from_secs(30), |b| b + Duration::from_millis(250));
        let answered = sent && ack_rx.recv_timeout(wait).is_ok();
        if budget.is_some() && !answered {
            // The writer is stuck behind something slow; it must not keep dropping stores later.
            *lock(&st.store_deadline) = None;
        }
        answered && st.dropped.load(Ordering::Relaxed) == dropped_before
    }

    /// Removes data, for one site (a registrable domain such as `example.com`; a URL or a
    /// partition key is reduced to its site) or, with `None`, everywhere. The cache entries
    /// of a site are those stored under its partition and those of its own URLs; cookies and
    /// HSTS hosts match the domain and its subdomains. Changes reach the disk before this returns.
    /// Cookies are removed from the shared [`cookie_jar`](Self::cookie_jar) as well. This does
    /// not touch the in-memory response cache of a `Client`; use `Client::clear_data` for both.
    pub fn clear(&self, what: ClearWhat, site: Option<&str>) -> Result<(), ProfileError> {
        let st = self.st();
        if st.mode == ProfileMode::ReadOnly {
            return Err(ProfileError::ReadOnly);
        }
        let site = site.map(site_of_key);
        let site = site.as_deref();
        // The tabs to open again and what tells where the user has been are browsing data;
        // bookmarks and settings are not.
        if what == ClearWhat::All && site.is_none() {
            for name in ["session", "visits", "zoom", "permissions"] {
                let _ = self.remove_own(name);
            }
        }
        if matches!(what, ClearWhat::Cache | ClearWhat::All) {
            // Writes still queued would otherwise bring the data back right after.
            self.flush();
            if let Some(d) = &st.disk {
                d.clear(site);
            }
            if let Some(b) = &st.blobs {
                b.clear(site);
            }
            // Code caches that an earlier build of the shell wrote straight into the profile
            // directory (`code/<hash of site>/...`): their names cannot be matched to a site, so a
            // cache clear without a site removes them all (they are only caches); a clear of one
            // site leaves them to the shell, which knows its own hash of the site.
            if let (None, Some(dir)) = (site, &st.dir) {
                let _ = fs::remove_dir_all(dir.join("code"));
            }
        }
        if matches!(what, ClearWhat::Cookies | ClearWhat::All) {
            match site {
                Some(s) => st.jar.remove_site(s),
                None => st.jar.clear(),
            }
        }
        if matches!(what, ClearWhat::Hsts | ClearWhat::All) {
            let mut h = lock(&st.hsts);
            h.clear(site);
            let dirty = h.dirty;
            drop(h);
            if dirty {
                st.notify(Kind::Hsts);
            }
        }
        if what == ClearWhat::All {
            let mut p = lock(&st.protos);
            match site {
                None => {
                    p.map.clear();
                    p.alt.clear();
                }
                Some(s) => {
                    p.map.retain(|k, _| site_of_url(k) != s);
                    p.alt.retain(|(partition, origin), _| partition != s && site_of_url(origin) != s);
                }
            }
            p.dirty = true;
            drop(p);
            st.notify(Kind::Protos);
        }
        self.flush();
        Ok(())
    }

    // ------------------------------------------------------------------ blob store

    /// Sets the size caps of a blob namespace (see [`BlobLimits`]; not persisted, set them at
    /// start). Lowering a cap takes effect at the next [`blob_put`](Self::blob_put) into it.
    pub fn blob_set_limits(&self, namespace: &str, limits: BlobLimits) {
        if let Some(b) = &self.st().blobs {
            b.set_limits(namespace, limits);
        }
    }

    /// Stores `bytes` under `(namespace, partition, key)` in the profile directory, replacing an
    /// earlier blob of that name, and evicts least recently used blobs of the partition and the
    /// namespace until their caps hold. `partition` is a site such as `https://example.com`
    /// ([`Profile::clear`] with a site removes the blobs of that site); it may be empty for data
    /// that belongs to no site. The write is atomic, the file `0600`, and with a profile key
    /// ([`Profile::open_with_key`]) names and bytes are encrypted.
    ///
    /// # Errors
    ///
    /// [`ProfileError::ReadOnly`] for ephemeral and read-only profiles (nothing is kept),
    /// [`ProfileError::TooLarge`] over [`BlobLimits::max_blob_bytes`], [`ProfileError::BadName`]
    /// for an empty or over-long namespace or key, [`ProfileError::Io`] otherwise.
    pub fn blob_put(&self, namespace: &str, partition: &str, key: &str, bytes: &[u8]) -> Result<(), ProfileError> {
        let Some(b) = &self.st().blobs else { return Err(ProfileError::ReadOnly) };
        b.put(namespace, partition, key, bytes).map_err(|e| match e {
            blobs::PutError::ReadOnly => ProfileError::ReadOnly,
            blobs::PutError::Name => ProfileError::BadName,
            blobs::PutError::TooLarge => ProfileError::TooLarge,
            blobs::PutError::Io(e) => ProfileError::Io(e),
        })
    }

    /// The blob stored under `(namespace, partition, key)`. `None` if there is none, it is larger
    /// than the namespace's cap now, or the file is damaged (it is removed then). Works on
    /// read-only profiles, which just never refresh the recency of what they read.
    pub fn blob_get(&self, namespace: &str, partition: &str, key: &str) -> Option<Vec<u8>> {
        self.st().blobs.as_ref()?.get(namespace, partition, key)
    }

    /// Removes one blob; whether there was one.
    pub fn blob_remove(&self, namespace: &str, partition: &str, key: &str) -> bool {
        self.st().blobs.as_ref().is_some_and(|b| b.remove(namespace, partition, key))
    }

    /// Schedules one bounded migration per writable profile on its writer thread.
    pub fn retire_blob_namespace(&self, namespace: &'static str) {
        let st = self.st();
        if let Some(store) = st.blobs.as_ref().filter(|_| st.mode == ProfileMode::ReadWrite) {
            store.retirement.call_once(|| {
                st.send(Job::Retire(namespace));
            });
        }
    }

    /// Removes all blobs of one partition of a namespace; returns how many.
    pub fn blob_remove_partition(&self, namespace: &str, partition: &str) -> usize {
        self.st().blobs.as_ref().map_or(0, |b| b.remove_partition(namespace, partition))
    }

    /// What the blob store holds, of one namespace or of all (`None`).
    pub fn blob_usage(&self, namespace: Option<&str>) -> BlobUsage {
        self.st().blobs.as_ref().map(|b| b.usage(namespace)).unwrap_or_default()
    }

    /// Bytes this profile occupies on disk.
    pub fn disk_usage(&self) -> DiskUsage {
        let st = self.st();
        let mut u = DiskUsage::default();
        if let Some(d) = &st.disk {
            let (n, logical, allocated) = d.usage();
            u.cache_entries = n;
            u.cache_bytes = logical;
            u.cache_allocated_bytes = allocated;
        }
        if let Some(dir) = &st.dir {
            let size = |p: PathBuf| fs::metadata(p).map_or(0, |m| m.len());
            u.cookies_bytes = size(dir.join(COOKIES_FILE));
            u.hsts_bytes = size(dir.join(HSTS_FILE));
            u.other_bytes = size(dir.join(PROTOS_FILE)) + size(dir.join("layout")) + size(dir.join("cache").join("index"));
        }
        if let Some(b) = &st.blobs {
            let bu = b.usage(None);
            u.blob_entries = bu.blobs;
            u.blob_bytes = bu.bytes;
        }
        u
    }

    /// Heap bytes held for this profile: cache index, cookies, HSTS table, queued writes.
    pub fn memory_usage(&self) -> usize {
        let st = self.st();
        st.disk.as_ref().map_or(0, DiskTier::memory_bytes)
            + st.blobs.as_ref().map_or(0, blobs::BlobStore::memory_bytes)
            + st.jar.used_bytes()
            + lock(&st.hsts).memory_bytes()
            + lock(&st.protos).map.len() * 96
            + st.pending.load(Ordering::Relaxed)
    }

    /// Counters since opening.
    pub fn stats(&self) -> ProfileStats {
        let st = self.st();
        let mut s = ProfileStats { dropped_writes: st.dropped.load(Ordering::Relaxed), hsts_upgrades: st.upgrades.load(Ordering::Relaxed), ..ProfileStats::default() };
        if let Some(d) = &st.disk {
            let c = &d.counters;
            s.disk_hits = c.hits.load(Ordering::Relaxed);
            s.disk_misses = c.misses.load(Ordering::Relaxed);
            s.disk_stores = c.stores.load(Ordering::Relaxed);
            s.disk_rejected = c.rejected.load(Ordering::Relaxed);
            s.disk_evictions = c.evictions.load(Ordering::Relaxed);
            s.disk_corrupt = c.corrupt.load(Ordering::Relaxed);
        }
        s
    }

    // ------------------------------------------------------------------ HSTS

    /// The https version of `url` if its host is a known HSTS host (RFC 6797 section 8.3: scheme
    /// `https`, port 80 becomes 443, other ports stay), else `None`. Never for IP addresses.
    /// `ws` becomes `wss` likewise.
    pub fn hsts_upgrade(&self, url: &Url) -> Option<Url> {
        let secure = match url.scheme() {
            "http" => "https",
            "ws" => "wss",
            _ => return None,
        };
        let host = match url.host()? {
            url::Host::Domain(d) => d,
            _ => return None,
        };
        if !lock(&self.st().hsts).is_known(host, unix_now()) {
            return None;
        }
        let mut u = url.clone();
        u.set_scheme(secure).ok()?;
        self.st().upgrades.fetch_add(1, Ordering::Relaxed);
        Some(u)
    }

    /// Whether `host` must be reached over https.
    pub fn is_hsts_host(&self, host: &str) -> bool {
        lock(&self.st().hsts).is_known(host, unix_now())
    }

    /// Processes a `Strict-Transport-Security` header received from `url`. Counts only for
    /// https URLs with a domain-name host.
    pub fn hsts_note(&self, url: &Url, header_value: &str) {
        if url.scheme() != "https" {
            return;
        }
        let Some(url::Host::Domain(host)) = url.host() else { return };
        let Some(p) = hsts::parse_header(header_value) else { return };
        let mut h = lock(&self.st().hsts);
        h.record(host, p, unix_now());
        let dirty = h.dirty;
        drop(h);
        if dirty {
            self.st().notify(Kind::Hsts);
        }
    }

    // ------------------------------------------------------------------ protocols

    pub(crate) fn protocol_note(&self, origin: &str, kind: ProtoKind) {
        let exp = unix_now() + if kind == ProtoKind::H2 { H2_TTL_SECS } else { H1_TTL_SECS };
        let mut p = lock(&self.st().protos);
        p.set(origin, kind, exp);
        let dirty = p.dirty;
        drop(p);
        if dirty {
            self.st().notify(Kind::Protos);
        }
    }

    /// Remembers where `origin` offers HTTP/3 (`None`: no longer), as learned on a page of the
    /// site of `partition`.
    #[cfg_attr(not(feature = "http3"), allow(dead_code))]
    pub(crate) fn alt_note(&self, partition: Option<&str>, origin: &str, alt: Option<(u16, u64)>) {
        let mut p = lock(&self.st().protos);
        p.set_alt(&partition.map(site_of_key).unwrap_or_default(), origin, alt.map(|(port, ma)| (port, unix_now() + ma.min(ALT_TTL_MAX_SECS))));
        let dirty = p.dirty;
        drop(p);
        if dirty {
            self.st().notify(Kind::Protos);
        }
    }

    /// The UDP port at which `origin` offers HTTP/3, if a page of that site has learned one.
    #[cfg_attr(not(feature = "http3"), allow(dead_code))]
    pub(crate) fn alt_port(&self, partition: Option<&str>, origin: &str) -> Option<u16> {
        let p = lock(&self.st().protos);
        if p.alt.is_empty() {
            return None;
        }
        let key = (partition.map(site_of_key).unwrap_or_default(), origin.to_string());
        p.alt.get(&key).filter(|(_, exp)| *exp > unix_now()).map(|(port, _)| *port)
    }

    /// Remembered protocols as `(origin, kind, seconds left)`.
    pub(crate) fn protocols(&self) -> Vec<(String, ProtoKind, u64)> {
        let now = unix_now();
        lock(&self.st().protos).map.iter().filter(|(_, v)| v.1 > now).map(|(k, v)| (k.clone(), v.0, v.1 - now)).collect()
    }

    // ------------------------------------------------------------------ disk cache (used by Client)

    /// Whether a response from `space` may be written to disk.
    fn may_store(&self, space: Option<AddressSpace>) -> bool {
        let st = self.st();
        st.mode == ProfileMode::ReadWrite
            && st.disk.is_some()
            && match space {
                Some(AddressSpace::Public) => true,
                Some(_) => st.opts.cache_private_networks,
                None => false,
            }
    }

    /// The largest body the disk tier takes from `space`; 0 if it takes none.
    pub(crate) fn disk_limit(&self, space: Option<AddressSpace>) -> usize {
        if self.may_store(space) { self.st().opts.max_entry_bytes } else { 0 }
    }

    pub(crate) fn disk_lookup(&self, partition: Option<&str>, url: &str, cur: &dyn Fn(&str) -> Option<String>) -> Option<DiskHit> {
        self.st().disk.as_ref()?.get(partition, url, cur, unix_now())
    }

    pub(crate) fn disk_store(&self, partition: Option<&str>, url: &str, resp: &Stored, fresh_for: Duration, vary: &[(String, Option<String>)], space: Option<AddressSpace>) {
        if !self.may_store(space) || resp.body.len() > self.disk_limit(space) {
            return;
        }
        let st = self.st();
        let Some(disk) = &st.disk else { return };
        let vary = vary.iter().map(|(n, v)| (n.clone(), disk.vary_hash(v.as_deref()))).collect();
        let job = Box::new(StoreJob { partition: partition.map(str::to_string), url: url.to_string(), response: resp.clone(), fresh_for, vary, space });
        let cost = job.cost();
        if st.pending.fetch_add(cost, Ordering::Relaxed) + cost > st.opts.max_pending_bytes {
            st.pending.fetch_sub(cost, Ordering::Relaxed);
            st.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        if !st.send(Job::Store(job)) {
            st.pending.fetch_sub(cost, Ordering::Relaxed);
        }
    }

    /// A `304` for a cached entry: update the disk entry in the background.
    pub(crate) fn disk_refresh_async(&self, partition: Option<&str>, url: &str, asked: &Validators, not_modified: &[(String, String)]) {
        if self.st().mode == ProfileMode::ReadWrite && self.st().disk.is_some() {
            self.st().send(Job::Refresh { partition: partition.map(str::to_string), url: url.to_string(), asked: asked.clone(), not_modified: not_modified.to_vec() });
        }
    }

    /// Like [`disk_refresh_async`](Self::disk_refresh_async) but at once, returning the updated response.
    pub(crate) fn disk_refresh_now(&self, partition: Option<&str>, url: &str, asked: &Validators, not_modified: &[(String, String)]) -> Option<Stored> {
        self.st().disk.as_ref()?.refresh(partition, url, asked, not_modified, unix_now(), true)
    }

    /// Number of entries in the disk cache index.
    pub fn disk_entries(&self) -> usize {
        self.st().disk.as_ref().map_or(0, DiskTier::len)
    }
}

impl State {
    fn send(&self, j: Job) -> bool {
        match &*lock(&self.tx) {
            Some(tx) => tx.send(j).is_ok(),
            None => false,
        }
    }

    fn notify(&self, k: Kind) {
        self.send(Job::Dirty(k));
    }

    fn write_small(&self, name: &str, bytes: &[u8], sync: bool) {
        if let Some(dir) = &self.dir {
            let sealed;
            let bytes = match &self.seal {
                Some(s) => {
                    sealed = s.seal(name, bytes);
                    &sealed[..]
                }
                None => bytes,
            };
            let _ = atomic_write_mkdir(&dir.join(name), bytes, sync);
        }
    }

    fn persist(&self, k: Kind, sync: bool) {
        let now = unix_now();
        match k {
            Kind::Cookies => self.write_small(COOKIES_FILE, &small::encode_cookies(&self.jar.persistent_cookies()), sync),
            Kind::Hsts => {
                let bytes = {
                    let mut h = lock(&self.hsts);
                    h.dirty = false;
                    h.encode(now)
                };
                self.write_small(HSTS_FILE, &bytes, sync);
            }
            Kind::Protos => {
                let bytes = {
                    let mut p = lock(&self.protos);
                    p.dirty = false;
                    p.encode(now)
                };
                self.write_small(PROTOS_FILE, &bytes, false);
            }
        }
    }
}

/// The background thread: serial cache writes, debounced small files.
fn writer(st: Arc<State>, rx: Receiver<Job>) {
    let kinds = [Kind::Cookies, Kind::Hsts, Kind::Protos];
    let mut due: [Option<Instant>; 3] = [None; 3];
    let mut index_due: Option<Instant> = None;
    let mut comp: Option<Compressor> = None;
    let slot = |k: Kind| kinds.iter().position(|x| *x == k).unwrap_or(0);
    let debounce = st.opts.debounce;
    let index_every = debounce.saturating_mul(5);
    loop {
        let next = due.iter().flatten().chain(index_due.iter()).min().copied();
        let job = match next {
            Some(t) => match rx.recv_timeout(t.saturating_duration_since(Instant::now())) {
                Ok(j) => Some(j),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => Some(Job::Shutdown),
            },
            // Idle: give the compressor's working memory back while waiting.
            None => {
                comp = None;
                match rx.recv() {
                    Ok(j) => Some(j),
                    Err(_) => Some(Job::Shutdown),
                }
            }
        };
        let now = Instant::now();
        let mut flush_all = false;
        let mut durable = false;
        let mut stop = false;
        let mut ack = None;
        match job {
            None => {}
            Some(Job::Retire(namespace)) => {
                if let Some(store) = &st.blobs {
                    store.retire(namespace);
                }
            }
            Some(Job::Store(j)) => {
                let late = lock(&st.store_deadline).is_some_and(|t| t <= now);
                if late {
                    st.dropped.fetch_add(1, Ordering::Relaxed);
                } else if let Some(d) = &st.disk {
                    d.put(&j, comp.get_or_insert_with(Compressor::new), unix_now());
                    index_due.get_or_insert(now + index_every);
                }
                st.pending.fetch_sub(j.cost(), Ordering::Relaxed);
            }
            Some(Job::Refresh { partition, url, asked, not_modified }) => {
                if let Some(d) = &st.disk {
                    d.refresh(partition.as_deref(), &url, &asked, &not_modified, unix_now(), false);
                    index_due.get_or_insert(now + index_every);
                }
            }
            Some(Job::Dirty(k)) => {
                due[slot(k)].get_or_insert(now + debounce);
            }
            Some(Job::Flush(a, d)) => {
                flush_all = true;
                durable = d;
                ack = Some(a);
                *lock(&st.store_deadline) = None;
            }
            Some(Job::Shutdown) => {
                flush_all = true;
                stop = true;
            }
        }
        for (i, k) in kinds.iter().enumerate() {
            if due[i].is_some_and(|t| flush_all || t <= now) {
                // The background writer waits for the device; a flush (the exit path) does not,
                // unless it was asked to.
                st.persist(*k, !flush_all || durable);
                due[i] = None;
            }
        }
        if let Some(d) = &st.disk {
            if flush_all || index_due.is_some_and(|t| t <= now) {
                // A flush or shutdown writes the index and removes the open marker: a process
                // that exits right after `flush()` leaves a cache that needs no repair.
                d.persist(if flush_all { Persist::Exit } else { Persist::Periodic });
                index_due = None;
            }
        }
        if let Some(a) = ack {
            let _ = a.send(());
        }
        if stop {
            return;
        }
    }
}
