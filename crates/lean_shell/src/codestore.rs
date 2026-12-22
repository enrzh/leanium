//! V8's code caches on disk, next to the HTTP cache of the profile.
//!
//! `<profile>/code/<site>/<script>` holds one cache each. A site is the
//! top-level one, so no page learns from the time a script takes to start what
//! was loaded elsewhere. Names are hashes, directories 0700, files 0600 and
//! replaced as a whole. The bytes are checked by the script engine, which
//! compiles from source if anything is wrong with them, so nothing here is
//! more than a missing cache. The oldest go when all are larger than
//! [`MAX_TOTAL`] or those of a site than [`MAX_SITE`].
//!
//! A script gets a cache when it is seen for the second time. `<site>/seen` has
//! what was seen once: the first 8 bytes of the last [`MAX_SEEN`] names.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use lean_js::{CodeCache, CodeCacheKey};
use lean_net::{registrable_domain, ClearWhat, Client, Profile, ProfileError, ProfileMode};
use lean_style::Url;

use crate::security::Origin;

/// Bytes of all caches of a profile.
const MAX_TOTAL: u64 = 64 << 20;
/// Bytes of those of one site.
const MAX_SITE: u64 = 16 << 20;
/// Bytes of one.
const MAX_FILE: u64 = 8 << 20;
/// Scripts remembered per site.
const MAX_SEEN: usize = 1024;
/// A file takes at least this much space.
const BLOCK: u64 = 4096;
const SEEN: &str = "seen";
const TEMPORARY: &str = ".tmp-";
/// A temporary file this old was left by a process that ended too early.
const STALE: Duration = Duration::from_secs(3600);

/// The code caches of one site, for as long as a page lives.
pub(crate) struct SiteCode {
    root: PathBuf,
    dir: PathBuf,
    writes: bool,
    /// Names seen before, read when first needed, and those seen now.
    seen: Option<Vec<u8>>,
    new: Vec<u8>,
    /// Caches that were of use.
    used: Vec<PathBuf>,
    stored: bool,
}

impl SiteCode {
    /// `None` if the profile keeps nothing or the page belongs to no site.
    pub fn open(profile: &Profile, origin: &Origin) -> Option<SiteCode> {
        if profile.mode() == ProfileMode::Ephemeral || origin.is_opaque() {
            return None;
        }
        let root = profile.path()?.join("code");
        let dir = root.join(name(&origin.site()));
        let writes = profile.mode() == ProfileMode::ReadWrite;
        Some(SiteCode { root, dir, writes, seen: None, new: Vec::new(), used: Vec::new(), stored: false })
    }

    pub fn get(&mut self, key: &CodeCacheKey) -> CodeCache {
        let path = self.dir.join(key.to_string());
        if let Some(bytes) = read(&path, MAX_FILE) {
            self.used.push(path);
            return CodeCache::Bytes(bytes.into());
        }
        if !self.writes {
            return CodeCache::Skip;
        }
        let dir = &self.dir;
        let seen = self.seen.get_or_insert_with(|| read(&dir.join(SEEN), 8 * MAX_SEEN as u64).unwrap_or_default());
        let mark = &key.as_bytes()[..8];
        let has = |all: &[u8]| all.chunks_exact(8).any(|m| m == mark);
        if has(seen) {
            return CodeCache::Wanted;
        }
        if !has(&self.new) && self.new.len() < 8 * MAX_SEEN {
            self.new.extend_from_slice(mark);
        }
        CodeCache::Skip
    }

    pub fn put(&mut self, key: &CodeCacheKey, bytes: &[u8]) {
        if self.writes && bytes.len() as u64 <= MAX_FILE {
            self.stored |= write(&self.root, &self.dir, &key.to_string(), bytes).is_ok();
        }
    }

    /// Writes down what was seen and used since the last call, and makes room.
    /// Errors are of no consequence.
    pub fn save(&mut self) {
        if !self.writes {
            return;
        }
        if !self.new.is_empty() {
            // Another page of the site may have added some meanwhile.
            let mut all = read(&self.dir.join(SEEN), 8 * MAX_SEEN as u64).unwrap_or_default();
            all.truncate(all.len() / 8 * 8);
            all.append(&mut self.new);
            all.drain(..all.len().saturating_sub(8 * MAX_SEEN));
            let _ = write(&self.root, &self.dir, SEEN, &all);
            self.seen = Some(all);
        }
        let now = SystemTime::now();
        for path in self.used.drain(..) {
            let _ = File::options().append(true).open(path).and_then(|f| f.set_modified(now));
        }
        if std::mem::take(&mut self.stored) {
            make_room(&self.root, MAX_TOTAL, MAX_SITE);
        }
    }
}

/// Removes data of a site, or of all with `None`, as
/// [`Client::clear_data`] does, and also what the shell keeps in the profile:
/// the code caches of scripts, which count as [`ClearWhat::Cache`].
///
/// # Errors
///
/// Those of [`Client::clear_data`].
pub fn clear_data(client: &Client, what: ClearWhat, site: Option<&str>) -> Result<(), ProfileError> {
    client.clear_data(what, site)?;
    let profile = client.profile();
    let (Some(root), true) = (profile.path(), profile.mode() == ProfileMode::ReadWrite) else { return Ok(()) };
    if !matches!(what, ClearWhat::Cache | ClearWhat::All) {
        return Ok(());
    }
    let root = root.join("code");
    let Some(site) = site else {
        let _ = fs::remove_dir_all(root);
        return Ok(());
    };
    let host = Url::parse(site).ok().and_then(|u| u.host_str().map(str::to_owned)).unwrap_or_else(|| site.to_owned());
    let domain = registrable_domain(&host).unwrap_or(&host);
    for scheme in ["http", "https"] {
        let _ = fs::remove_dir_all(root.join(name(&format!("{scheme}://{domain}"))));
    }
    Ok(())
}

/// Bytes and number of the code caches in a profile.
pub(crate) fn usage(profile: &Profile) -> (u64, usize) {
    let files = profile.path().map(|p| list(&p.join("code"))).unwrap_or_default();
    (files.iter().map(|f| f.bytes).sum(), files.len())
}

fn name(site: &str) -> String {
    let hash = ring::digest::digest(&ring::digest::SHA256, site.as_bytes());
    hash.as_ref()[..16].iter().map(|b| format!("{b:02x}")).collect()
}

fn read(path: &Path, most: u64) -> Option<Vec<u8>> {
    let file = File::open(path).ok()?;
    let len = file.metadata().ok().filter(|m| m.is_file())?.len();
    if len == 0 || len > most {
        return None;
    }
    let mut bytes = Vec::with_capacity(len as usize);
    file.take(most).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

fn write(root: &Path, dir: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    for dir in [root, dir] {
        match fs::DirBuilder::new().mode(0o700).create(dir) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            _ => {}
        }
    }
    let number = NEXT.fetch_add(1, Ordering::Relaxed);
    let temporary = dir.join(format!("{TEMPORARY}{}-{number}", std::process::id()));
    let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&temporary)?;
    let done = file.write_all(bytes).and_then(|()| fs::rename(&temporary, dir.join(name)));
    if done.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    done
}

struct Entry {
    path: PathBuf,
    site: PathBuf,
    bytes: u64,
    at: SystemTime,
}

/// All caches, without the lists of what was seen.
fn list(root: &Path) -> Vec<Entry> {
    let mut all = Vec::new();
    for site in fs::read_dir(root).into_iter().flatten().flatten() {
        for file in fs::read_dir(site.path()).into_iter().flatten().flatten() {
            let Ok(meta) = file.metadata() else { continue };
            if meta.is_file() && file.file_name() != SEEN {
                let at = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                let bytes = meta.len().div_ceil(BLOCK).max(1) * BLOCK;
                all.push(Entry { path: file.path(), site: site.path(), bytes, at });
            }
        }
    }
    all
}

/// Removes what was not used for longest until the rest is small enough.
fn make_room(root: &Path, most: u64, most_per_site: u64) {
    let mut all = list(root);
    let now = SystemTime::now();
    all.retain(|e| {
        if !e.path.file_name().is_some_and(|n| n.to_string_lossy().starts_with(TEMPORARY)) {
            return true;
        }
        if now.duration_since(e.at).is_ok_and(|age| age > STALE) {
            let _ = fs::remove_file(&e.path);
        }
        false
    });
    all.sort_by_key(|e| std::cmp::Reverse(e.at));
    let mut total = 0;
    let mut sites = std::collections::HashMap::<PathBuf, u64>::new();
    for e in all {
        let site = sites.entry(e.site).or_default();
        if total + e.bytes > most || *site + e.bytes > most_per_site {
            let _ = fs::remove_file(&e.path);
            continue;
        }
        total += e.bytes;
        *site += e.bytes;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_oldest_go_first() {
        let root = std::env::temp_dir().join(format!("leanium-codestore-{}", std::process::id()));
        let (a, b) = (root.join("a"), root.join("b"));
        fs::create_dir_all(&root).unwrap();
        for (i, (dir, file)) in [(&a, "1"), (&a, "2"), (&b, "3"), (&b, "4"), (&a, "5")].into_iter().enumerate() {
            write(&root, dir, file, &[7; 5000]).unwrap();
            let at = SystemTime::now() - Duration::from_secs(1000 - i as u64);
            File::options().append(true).open(dir.join(file)).unwrap().set_modified(at).unwrap();
        }
        write(&root, &a, SEEN, &[1; 8]).unwrap();
        let left = || {
            let mut names: Vec<_> = list(&root).iter().map(|e| e.path.file_name().unwrap().to_owned()).collect();
            names.sort();
            names.into_iter().map(|n| n.into_string().unwrap()).collect::<String>()
        };
        make_room(&root, 1 << 20, 1 << 20);
        assert_eq!(left(), "12345");
        // Each takes two blocks.
        make_room(&root, 1 << 20, 4 * BLOCK);
        assert_eq!(left(), "2345");
        make_room(&root, 6 * BLOCK, 1 << 20);
        assert_eq!(left(), "345");
        assert!(a.join(SEEN).exists());
        fs::remove_dir_all(root).unwrap();
    }
}
