//! V8's code caches in the profile, next to the HTTP cache.
//!
//! They are blobs of the profile ([`Profile::blob_put`]), which keeps them
//! private, encrypts them if it has a key, holds them to its limits and removes
//! them with the cache of their site. The partition is the top-level site, so
//! no page learns from the time a script takes to start what was loaded
//! elsewhere. The bytes are checked by the script engine, which compiles from
//! source if anything is wrong with them, so nothing here is more than a
//! missing cache.
//!
//! A script gets a cache when it is seen for the second time. One blob per site
//! lists what was seen once: the first 8 bytes of the last [`MAX_SEEN`] names.
//!
//! Nothing is written while the page works: new caches are collected and
//! written by [`SiteCode::save`], at the latest when the page is gone.

use std::fs;

use lean_js::{CodeCache, CodeCacheKey};
use lean_net::{BlobLimits, ClearWhat, Client, Profile, ProfileError, ProfileMode};

use crate::security::Origin;

/// Where a document has its code caches.
pub(crate) enum PageCode {
    /// Here.
    Own(SiteCode),
    /// This is a page process, and the browser has them. It knows the document by this number.
    Far(u32),
}

impl PageCode {
    /// `None` if the document has none and wants none, now and later.
    pub fn get(&mut self, key: &CodeCacheKey) -> Option<CodeCache> {
        match self {
            PageCode::Own(site) => Some(site.get(key)),
            PageCode::Far(document) => crate::far::keep::code(*document, key),
        }
    }

    pub fn put(&mut self, key: &CodeCacheKey, bytes: Vec<u8>) {
        match self {
            PageCode::Own(site) => site.put(key, bytes),
            PageCode::Far(document) => crate::far::keep::put_code(*document, key, &bytes),
        }
    }

    /// Writes down what was made. The browser does that by itself.
    pub fn save(&mut self) {
        if let PageCode::Own(site) = self {
            site.save();
        }
    }
}

/// The caches, and the lists of what was seen. Two namespaces, so that the lists
/// are not driven out by the caches.
const OWN: [&str; 2] = ["code-own", "code-seen"];
/// Those that page processes have made: they go to such processes only, as the engine
/// does not notice everything that is wrong with bytes made on purpose.
const FAR: [&str; 2] = ["code-far", "code-far-seen"];
/// Where both were before. Nothing is read from there.
const MIXED: &str = "code";
/// The name of a list.
const LIST: &str = "code-seen";
/// Bytes of one cache, of those of one site, and of all of a profile.
const LIMITS: BlobLimits =
    BlobLimits { max_blob_bytes: 8 << 20, max_partition_bytes: 16 << 20, max_namespace_bytes: 64 << 20 };
const SEEN_LIMITS: BlobLimits =
    BlobLimits { max_blob_bytes: 16 << 10, max_partition_bytes: 16 << 10, max_namespace_bytes: 4 << 20 };
/// Scripts remembered per site.
const MAX_SEEN: usize = 1024;
/// Bytes of a name in the list.
const MARK: usize = 8;

/// The code caches of one site, for as long as a page lives.
pub(crate) struct SiteCode {
    profile: Profile,
    spaces: [&'static str; 2],
    site: String,
    writes: bool,
    /// Names seen before, read when first needed, and those seen now.
    seen: Option<Vec<u8>>,
    new: Vec<u8>,
    /// Caches to be written.
    made: Vec<(String, Vec<u8>)>,
}

impl SiteCode {
    /// `None` if the profile keeps nothing or the page belongs to no site.
    pub fn open(profile: &Profile, origin: &Origin) -> Option<SiteCode> {
        Self::open_in(OWN, profile, origin)
    }

    /// The same for a page process.
    pub fn open_far(profile: &Profile, origin: &Origin) -> Option<SiteCode> {
        Self::open_in(FAR, profile, origin)
    }

    fn open_in(spaces: [&'static str; 2], profile: &Profile, origin: &Origin) -> Option<SiteCode> {
        if profile.mode() == ProfileMode::Ephemeral || origin.is_opaque() {
            return None;
        }
        profile.blob_set_limits(spaces[0], LIMITS);
        profile.blob_set_limits(spaces[1], SEEN_LIMITS);
        let writes = profile.mode() == ProfileMode::ReadWrite;
        Some(SiteCode { profile: profile.clone(), spaces, site: origin.site(), writes, seen: None, new: Vec::new(), made: Vec::new() })
    }

    pub fn get(&mut self, key: &CodeCacheKey) -> CodeCache {
        if let Some(bytes) = self.profile.blob_get(self.spaces[0], &self.site, &key.to_string()) {
            return CodeCache::Bytes(bytes.into());
        }
        if !self.writes {
            return CodeCache::Skip;
        }
        let (profile, site, [_, list]) = (&self.profile, &self.site, self.spaces);
        let seen = self.seen.get_or_insert_with(|| profile.blob_get(list, site, LIST).unwrap_or_default());
        let mark = &key.as_bytes()[..MARK];
        let has = |all: &[u8]| all.chunks_exact(MARK).any(|m| m == mark);
        if has(seen) {
            return CodeCache::Wanted;
        }
        if !has(&self.new) && self.new.len() < MARK * MAX_SEEN {
            self.new.extend_from_slice(mark);
        }
        CodeCache::Skip
    }

    pub fn put(&mut self, key: &CodeCacheKey, bytes: Vec<u8>) {
        let held: u64 = self.made.iter().map(|m| m.1.len() as u64).sum();
        let len = bytes.len() as u64;
        if self.writes && len <= LIMITS.max_blob_bytes && held + len <= LIMITS.max_partition_bytes {
            self.made.push((key.to_string(), bytes));
        }
    }

    /// [`save`](Self::save) on a thread of its own, so that nobody waits for the disk.
    pub fn save_later(&mut self) {
        let part = SiteCode { profile: self.profile.clone(), spaces: self.spaces, site: self.site.clone(), writes: self.writes, seen: None, new: Vec::new(), made: std::mem::take(&mut self.made) };
        // It writes when it is dropped, also if there is no thread.
        let _ = std::thread::Builder::new().name("page code".into()).stack_size(256 << 10).spawn(move || drop(part));
    }

    /// Writes down what was made and seen since the last call. Errors are of no
    /// consequence.
    pub fn save(&mut self) {
        let [code, list] = self.spaces;
        for (key, bytes) in self.made.drain(..) {
            let _ = self.profile.blob_put(code, &self.site, &key, &bytes);
        }
        if self.new.is_empty() || !self.writes {
            return;
        }
        // Another page of the site may have added some meanwhile.
        let mut all = self.profile.blob_get(list, &self.site, LIST).unwrap_or_default();
        all.truncate(all.len() / MARK * MARK);
        all.append(&mut self.new);
        all.drain(..all.len().saturating_sub(MARK * MAX_SEEN));
        let _ = self.profile.blob_put(list, &self.site, LIST, &all);
        self.seen = Some(all);
        // Where earlier versions of this module kept the caches.
        self.profile.blob_remove_partition(MIXED, &self.site);
        if let Some(old) = self.profile.path().map(|p| p.join("code")).filter(|p| p.is_dir()) {
            let _ = fs::remove_dir_all(old);
        }
    }
}

impl Drop for SiteCode {
    fn drop(&mut self) {
        self.save();
    }
}

/// Removes data of a site, or of all with `None`: [`Client::clear_data`]. The
/// code caches of scripts count as [`ClearWhat::Cache`], the databases of pages as
/// [`ClearWhat::Cookies`].
///
/// # Errors
///
/// Those of [`Client::clear_data`].
pub fn clear_data(client: &Client, what: ClearWhat, site: Option<&str>) -> Result<(), ProfileError> {
    client.clear_data(what, site)?;
    crate::databases::clear(client.profile(), what, site).map_err(ProfileError::Io)
}

/// Bytes and number of the code caches in a profile.
pub(crate) fn usage(profile: &Profile) -> (u64, usize) {
    let [own, far] = [OWN, FAR].map(|spaces| profile.blob_usage(Some(spaces[0])));
    (own.allocated_bytes + far.allocated_bytes, own.blobs + far.blobs)
}
