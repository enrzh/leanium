//! Older profiles could hold both IndexedDB and OPFS in a single file.
//! Their key prefixes are disjoint (lean_js databases.rs and own_files.rs).
use super::*;

#[derive(Default)]
pub(super) enum State {
    #[default]
    Unchecked,
    Separate,
    Mixed(Arc<Mutex<FileStore>>),
}

impl State {
    pub(super) fn has_database(&self) -> bool {
        match self {
            Self::Mixed(store) => lock(store).keys.contains_key(&b"m"[..]),
            _ => true,
        }
    }
}

impl Files {
    // Check once, before either store can have a writer. Every file or directory
    // creation wrote the counter n. IndexedDB never writes that key.
    pub(super) fn check_legacy(&mut self) -> Result<(), StoreError> {
        if !matches!(self.legacy, State::Unchecked) {
            return Ok(());
        }
        let path = self.path(LEGACY_FILES);
        let target = self.dir.join(OPFS);
        if !target.try_exists().map_err(failed)? && path.try_exists().map_err(failed)? {
            let old = FileStore::open(
                path.clone(),
                LEGACY_FILES,
                self.cipher.clone(),
                self.gate.clone(),
                self.quota,
            )?;
            if old.keys.contains_key(&b"n"[..]) {
                if old.keys.keys().any(|key| !private_key(key)) {
                    // Both must remain usable even at the site quota.
                    self.legacy = State::Mixed(Arc::new(Mutex::new(old)));
                    return Ok(());
                }
                drop(old);
                let gone = lock(&self.gate.gone);
                if *gone {
                    return Err(damaged());
                }
                fs::rename(path, target).map_err(failed)?;
                sync_dir(Some(&self.dir));
            }
        }
        self.legacy = State::Separate;
        Ok(())
    }

    pub(super) fn legacy_store(
        &mut self,
        files: bool,
    ) -> Result<Option<Box<dyn DatabaseStore>>, StoreError> {
        self.check_legacy()?;
        match &self.legacy {
            State::Mixed(store) => Ok(Some(Box::new(View {
                store: store.clone(),
                files,
            }))),
            _ => Ok(None),
        }
    }
}

fn private_key(key: &[u8]) -> bool {
    matches!(key.first().copied(), Some(b'c' | b'f' | b'n' | b's' | b't'))
}

struct View {
    store: Arc<Mutex<FileStore>>,
    files: bool,
}

impl DatabaseStore for View {
    fn get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError> {
        if private_key(key) != self.files {
            return Ok(None);
        }
        lock(&self.store).get(key)
    }

    fn scan(
        &mut self,
        start: &[u8],
        end: &[u8],
        reverse: bool,
        keys_only: bool,
        each: &mut dyn FnMut(&[u8], &[u8]) -> bool,
    ) -> Result<(), StoreError> {
        lock(&self.store).scan(start, end, reverse, keys_only, &mut |k, v| {
            private_key(k) != self.files || each(k, v)
        })
    }

    fn commit(&mut self, mut changes: Vec<StoreChange>, durable: bool) -> Result<(), StoreError> {
        // deleteDatabase clears the whole key space in a single batch. Keep
        // that atomic, but exclude all file keys.
        if !self.files
            && matches!(changes.as_slice(), [StoreChange::DeleteRange(a,b)] if a.is_empty() && b.as_slice() == [255])
        {
            changes = b"bgimprvz"
                .iter()
                .map(|&k| StoreChange::DeleteRange(vec![k], vec![k + 1]))
                .collect();
        }
        for change in &changes {
            let key = match change {
                StoreChange::Put(k, _) | StoreChange::Delete(k) => k,
                StoreChange::DeleteRange(a, b) => {
                    let Some(&first) = a.first() else {
                        return Err(damaged());
                    };
                    if b.as_slice() > &[first.saturating_add(1)][..] {
                        return Err(damaged());
                    }
                    a
                }
            };
            if private_key(key) != self.files {
                return Err(damaged());
            }
        }
        lock(&self.store).commit(changes, durable)
    }
}
