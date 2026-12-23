//! Which fonts are installed.
//!
//! On macOS, asking the system for all of them takes 25 to 40 ms and 3 MB, a
//! multiple of what a small page needs for everything else. So this module
//! only reads the names in the files of the font directories, on a few
//! threads; what a family has to offer is found out when a page names it.
//! Families in other places, such as those activated by a program, are not
//! found: asking CoreText for a name may make it look for a download, which
//! can take minutes, and pages must not cause that. Other systems have their
//! own index.

use fontique::{Collection, CollectionOptions, FallbackKey, FamilyId, FamilyInfo, GenericFamily};

/// A collection that knows nothing of the system.
pub(crate) fn empty() -> Collection {
    Collection::new(CollectionOptions {
        shared: false,
        system_fonts: false,
    })
}

#[cfg(target_os = "macos")]
pub(crate) use index::Installed;

/// The index that `fontique` makes with fontconfig or DirectWrite.
#[cfg(not(target_os = "macos"))]
pub(crate) struct Installed(std::sync::Mutex<Collection>);

#[cfg(not(target_os = "macos"))]
impl Installed {
    pub fn new() -> Self {
        Self(std::sync::Mutex::new(Collection::new(CollectionOptions {
            shared: false,
            system_fonts: true,
        })))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Collection> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn by_name(&self, name: &str) -> Option<FamilyId> {
        self.lock().family_id(name)
    }

    pub fn family(&self, id: FamilyId) -> Option<FamilyInfo> {
        self.lock().family(id)
    }

    pub fn generic(&self, family: GenericFamily) -> Vec<FamilyId> {
        self.lock().generic_families(family).collect()
    }

    pub fn fallbacks(&self, key: FallbackKey) -> Vec<FamilyId> {
        self.lock().fallback_families(key).collect()
    }

    pub fn any(&self) -> Option<FamilyId> {
        self.lock().family_ids().next()
    }
}

#[cfg(target_os = "macos")]
mod index {
    use super::*;
    use crate::glyphs::QuickState;
    use fontique::{Script, ScriptExt};
    use skrifa::raw::tables::name::{Name, NameId, NameRecord};
    use skrifa::raw::{FontData, FontRead};
    use std::collections::HashMap;
    use std::fs::File;
    use std::os::unix::fs::FileExt;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Mutex, MutexGuard, OnceLock};
    use std::thread;

    /// Threads that read names.
    const READERS: usize = 4;
    /// Directories in directories that are looked at.
    const MAX_DEPTH: usize = 8;
    /// Bytes that are read of a file and decoded from it, so that a broken one
    /// with many faces or names in the same place ends soon. The largest of
    /// macOS needs 200 KB.
    const MAX_READ: usize = 8 << 20;

    /// A family in the font directories.
    struct Family {
        name: Box<str>,
        /// Numbers of its files, in order.
        files: Vec<u32>,
        /// Its faces, once they are asked for. `None` if they are broken.
        found: OnceLock<Option<FamilyInfo>>,
    }

    /// The index does not change. Only what is slow, reading a file or asking
    /// the system, comes later, and nobody waits for the files of others.
    pub(crate) struct Installed {
        files: Vec<PathBuf>,
        families: Vec<Family>,
        /// Families by all of their names, in lower case.
        names: HashMap<Box<str>, u32>,
        opened: Mutex<HashMap<FamilyId, FamilyInfo, QuickState>>,
        fallbacks: Mutex<HashMap<FallbackKey, Option<FamilyId>>>,
    }

    fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
        mutex.lock().unwrap_or_else(|e| e.into_inner())
    }

    impl Installed {
        pub fn new() -> Self {
            let mut files = Vec::new();
            let home = std::env::var_os("HOME").map(PathBuf::from);
            let roots = [home.as_deref().unwrap_or(Path::new("/")), Path::new("/"), Path::new("/Network"), Path::new("/System")];
            for root in roots {
                list(&root.join("Library/Fonts"), 0, &mut files);
            }
            downloaded(Path::new("/System/Library/AssetsV2"), &mut files);
            files.sort_unstable();
            files.dedup();
            Self::of(files)
        }

        fn of(files: Vec<PathBuf>) -> Self {
            let mut families: Vec<Family> = Vec::new();
            let mut names: HashMap<Box<str>, u32> = HashMap::new();
            for (file, faces) in read_all(&files) {
                for mut face in faces {
                    let first = face.remove(0);
                    let key = lower(&first);
                    let family = match names.get(&key) {
                        Some(f) => *f,
                        None => {
                            let number = families.len() as u32;
                            families.push(Family {
                                name: first.into(),
                                files: Vec::new(),
                                found: OnceLock::new(),
                            });
                            names.insert(key, number);
                            number
                        }
                    };
                    for alias in face {
                        names.entry(lower(&alias)).or_insert(family);
                    }
                    let own = &mut families[family as usize].files;
                    if own.last() != Some(&file) {
                        own.push(file);
                    }
                }
            }
            Self {
                files,
                families,
                names,
                opened: Mutex::default(),
                fallbacks: Mutex::default(),
            }
        }

        /// The family with a name, whatever its case.
        pub fn by_name(&self, name: &str) -> Option<FamilyId> {
            self.open(*self.names.get(&lower(name))? as usize)
        }

        fn open(&self, family: usize) -> Option<FamilyId> {
            let f = self.families.get(family)?;
            let info = f.found.get_or_init(|| {
                let files = f.files.iter().filter_map(|n| self.files.get(*n as usize));
                let info = load(files, &f.name)?;
                lock(&self.opened).insert(info.id(), info.clone());
                Some(info)
            });
            info.as_ref().map(FamilyInfo::id)
        }

        pub fn family(&self, id: FamilyId) -> Option<FamilyInfo> {
            lock(&self.opened).get(&id).cloned()
        }

        pub fn generic(&self, family: GenericFamily) -> Vec<FamilyId> {
            let names: &[&str] = match family {
                GenericFamily::Serif => &["Times", "Times New Roman"],
                GenericFamily::SansSerif => &["Helvetica"],
                GenericFamily::Monospace => &["Courier", "Courier New"],
                GenericFamily::Cursive => &["Apple Chancery"],
                GenericFamily::Fantasy => &["Papyrus"],
                GenericFamily::SystemUi => &["System Font", ".SF NS"],
                GenericFamily::Emoji => &["Apple Color Emoji"],
                GenericFamily::Math => &["STIX Two Math"],
                _ => &[],
            };
            names.iter().filter_map(|n| self.by_name(n)).collect()
        }

        /// The family that the system uses for a script.
        pub fn fallbacks(&self, key: FallbackKey) -> Vec<FamilyId> {
            let known = lock(&self.fallbacks).get(&key).copied();
            let found = known.unwrap_or_else(|| {
                let found = self.fallback(&key);
                lock(&self.fallbacks).insert(key, found);
                found
            });
            found.into_iter().collect()
        }

        fn fallback(&self, key: &FallbackKey) -> Option<FamilyId> {
            let script = key.script();
            let name = lean_sys::fallback_font(script.sample()?, key.locale_str())?;
            if let Some(id) = self.by_name(&name) {
                return Some(id);
            }
            // PingFang has outlines that nothing here can draw.
            let is = |tags: &[&[u8; 4]]| tags.iter().any(|t| script == Script::from_bytes(**t));
            match () {
                _ if is(&[b"Hani", b"Hans"]) => self.by_name("Heiti SC"),
                _ if is(&[b"Hant"]) => self.by_name("Heiti TC"),
                _ => None,
            }
        }

        /// Some family, if there is one.
        pub fn any(&self) -> Option<FamilyId> {
            (0..self.families.len()).find_map(|f| self.open(f))
        }

        #[cfg(test)]
        pub fn names(&self) -> impl Iterator<Item = &str> {
            self.names.keys().map(|n| &**n)
        }
    }

    fn lower(name: &str) -> Box<str> {
        name.chars().flat_map(char::to_lowercase).collect::<String>().into()
    }

    fn load(files: impl IntoIterator<Item = impl AsRef<Path>>, name: &str) -> Option<FamilyInfo> {
        let mut c = empty();
        c.load_fonts_from_paths(files);
        c.family_by_name(name)
    }

    /// Fonts that the system downloads when they are first used. The directory
    /// with the highest number is the one in use.
    fn downloaded(assets: &Path, out: &mut Vec<PathBuf>) {
        let entries = std::fs::read_dir(assets).into_iter().flatten().flatten();
        let versions = entries.filter_map(|e| {
            let name = e.file_name();
            let number = name.to_str()?.strip_prefix("com_apple_MobileAsset_Font")?.parse::<u32>();
            Some((number.ok()?, e.path()))
        });
        let Some((_, newest)) = versions.max() else {
            return;
        };
        for asset in std::fs::read_dir(newest).into_iter().flatten().flatten() {
            list(&asset.path().join("AssetData"), MAX_DEPTH, out);
        }
    }

    fn list(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            // Only links cost a look at the file.
            let kind = entry.file_type();
            let (is_dir, is_file) = match kind {
                Ok(k) if k.is_symlink() => (path.is_dir(), path.is_file()),
                Ok(k) => (k.is_dir(), k.is_file()),
                Err(_) => (false, false),
            };
            if is_file {
                out.push(path);
            } else if is_dir && depth < MAX_DEPTH {
                list(&path, depth + 1, out);
            }
        }
    }

    /// The family names of each face of a file, the main one first.
    type Faces = Vec<Vec<String>>;

    /// Reads the names in all files. Those without any are left out.
    fn read_all(files: &[PathBuf]) -> Vec<(u32, Faces)> {
        let next = AtomicUsize::new(0);
        let read = || {
            let mut out = Vec::new();
            let mut buffer = Vec::new();
            loop {
                let n = next.fetch_add(1, Ordering::Relaxed);
                let Some(file) = files.get(n) else {
                    return out;
                };
                let faces = faces(file, &mut buffer).unwrap_or_default();
                if !faces.is_empty() {
                    out.push((n as u32, faces));
                }
            }
        };
        let mut all = thread::scope(|s| {
            let helpers = READERS.min(files.len() / 16);
            let helpers: Vec<_> = (0..helpers.saturating_sub(1))
                .filter_map(|_| thread::Builder::new().name("lean-fonts".into()).spawn_scoped(s, read).ok())
                .collect();
            let mut all = read();
            for h in helpers {
                all.extend(h.join().unwrap_or_default());
            }
            all
        });
        all.sort_unstable_by_key(|(n, _)| *n);
        all
    }

    fn be32(bytes: &[u8], at: usize) -> Option<u32> {
        let b = bytes.get(at..at.checked_add(4)?)?;
        Some(u32::from_be_bytes(b.try_into().ok()?))
    }

    /// A font file and its first bytes, where most of what is needed is.
    struct Start<'a> {
        file: File,
        head: &'a [u8],
        /// How many bytes may still be read or decoded.
        room: usize,
    }

    impl Start<'_> {
        /// Some bytes of the file, all of them or `None`.
        fn read<'b>(&'b mut self, at: u64, len: usize, buffer: &'b mut Vec<u8>) -> Option<&'b [u8]> {
            self.room = self.room.checked_sub(len)?;
            let start = usize::try_from(at).ok()?;
            if let Some(near) = self.head.get(start..).and_then(|d| d.get(..len)) {
                return Some(near);
            }
            buffer.resize(len, 0);
            self.file.read_exact_at(buffer, at).ok()?;
            Some(buffer)
        }
    }

    /// Reads what it needs of a file with few calls: a mapped file costs more.
    fn faces(path: &Path, buffer: &mut Vec<u8>) -> Option<Faces> {
        let file = File::open(path).ok()?;
        let mut head = [0u8; 4096];
        let len = file.read_at(&mut head, 0).ok()?;
        let mut start = Start { file, head: &head[..len], room: MAX_READ };
        if start.head.get(..4)? != b"ttcf" {
            return Some(names(&mut start, 0, buffer).into_iter().collect());
        }
        // The count may be wrong, so it goes by the file, and a few at a time.
        let fit = start.file.metadata().ok()?.len().saturating_sub(12) / 4;
        let count = u64::from(be32(start.head, 8)?).min(fit);
        let (mut out, mut places) = (Vec::new(), Vec::new());
        for first in (0..count).step_by(256) {
            let len = 4 * (count - first).min(256) as usize;
            let Some(some) = start.read(12 + 4 * first, len, buffer) else {
                break;
            };
            places.clear();
            places.extend(some.as_chunks::<4>().0.iter().map(|p| u32::from_be_bytes(*p)));
            for place in &places {
                out.extend(names(&mut start, *place, buffer));
            }
        }
        Some(out)
    }

    /// The names of the face whose table directory is at `at`.
    fn names(start: &mut Start, at: u32, buffer: &mut Vec<u8>) -> Option<Vec<String>> {
        let top = start.read(at.into(), 12, buffer)?;
        if !matches!(top.get(..4)?, [0, 1, 0, 0] | b"OTTO" | b"true") {
            return None;
        }
        let tables = usize::from(u16::from_be_bytes([top[4], top[5]]));
        let mut place = None;
        for record in start.read(u64::from(at) + 12, 16 * tables, buffer)?.as_chunks::<16>().0 {
            match &record[..4] {
                // Outlines that nothing here can draw.
                b"hvgl" => return None,
                b"name" => place = Some((be32(record, 8)?, be32(record, 12)? as usize)),
                _ => {}
            }
        }
        let (offset, len) = place?;
        let mut room = start.room.checked_sub(len)?;
        let table = Name::read(FontData::new(start.read(offset.into(), len, buffer)?)).ok()?;
        let family = all_names(&table, NameId::TYPOGRAPHIC_FAMILY_NAME, &mut room);
        let found = family.or_else(|| all_names(&table, NameId::FAMILY_NAME, &mut room));
        // Faces without this name are not usable elsewhere, either.
        let usable = table.name_record().iter().any(|r| r.name_id() == NameId::POSTSCRIPT_NAME);
        start.room = room;
        found.filter(|_| usable)
    }

    /// All names of a kind that are not empty, once each, the English one or
    /// else the first one in front. Takes what it decodes from `room`.
    fn all_names(table: &Name, id: NameId, room: &mut usize) -> Option<Vec<String>> {
        let records: Vec<&NameRecord> = table.name_record().iter().filter(|r| r.name_id() == id).collect();
        let english = records.iter().position(|r| r.language_id() == 0x0409);
        let main = english.or_else(|| records.iter().position(|r| r.language_id() == 0)).unwrap_or(0);
        let mut text = |r: &NameRecord| -> Option<String> {
            *room = room.checked_sub(usize::from(r.length()))?;
            let text: String = r.string(table.string_data()).ok()?.chars().collect();
            (!text.is_empty()).then_some(text)
        };
        let first = records.get(main).and_then(|r| text(r));
        let others = records.iter().enumerate().filter(|(i, _)| *i != main);
        let mut out: Vec<String> = others.filter_map(|(_, r)| text(r)).collect();
        // Their order says nothing, unless one of them has to be the main one.
        let first = match first {
            Some(first) => first,
            None if out.is_empty() => return None,
            None => out.remove(0),
        };
        out.sort_unstable();
        out.dedup();
        out.retain(|n| *n != first);
        out.insert(0, first);
        Some(out)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use fontique::FontInfo;

        /// What tells two faces apart.
        fn face(f: &FontInfo) -> String {
            let fontique::SourceKind::Path(path) = f.source().kind() else {
                return String::new();
            };
            format!("{path:?} {} {:?} {:?} {:?} {}", f.index(), f.width(), f.style(), f.weight(), f.axes().len())
        }

        fn faces_of(f: &FamilyInfo) -> Vec<String> {
            let mut all: Vec<String> = f.fonts().iter().map(face).collect();
            all.sort_unstable();
            all
        }

        #[test]
        fn has_what_the_system_lists() {
            let mut theirs = Collection::new(CollectionOptions {
                shared: false,
                system_fonts: true,
            });
            let ours = Installed::new();
            let names: Vec<String> = theirs.family_names().map(str::to_owned).collect();
            assert!(names.len() > 100);
            for name in &names {
                let theirs = theirs.family_by_name(name).expect("listed");
                let id = ours.by_name(name).unwrap_or_else(|| panic!("{name} is missing"));
                let family = ours.family(id).expect("opened");
                assert_eq!(family.name(), theirs.name(), "{name}");
                assert_eq!(faces_of(&family), faces_of(&theirs), "{name}");
            }
            let names: std::collections::HashSet<Box<str>> = names.iter().map(|n| lower(n)).collect();
            for name in ours.names() {
                assert!(names.contains(name), "{name} is not installed");
            }
            for g in [GenericFamily::Serif, GenericFamily::SystemUi, GenericFamily::Monospace, GenericFamily::Emoji] {
                let theirs: Vec<FamilyId> = theirs.generic_families(g).collect();
                assert_eq!(ours.generic(g).len(), theirs.len(), "{g:?}");
            }
        }

        #[test]
        fn scripts_have_the_same_fallback() {
            let mut theirs = Collection::new(CollectionOptions {
                shared: false,
                system_fonts: true,
            });
            let ours = Installed::new();
            for tag in [b"Hani", b"Hant", b"Arab", b"Thai", b"Deva", b"Kana", b"Latn", b"Hebr"] {
                for lang in [None, Some("ja"), Some("zh-Hant")] {
                    let lang = lang.and_then(|l| fontique::Language::parse(l).ok());
                    let key = FallbackKey::new(Script::from_bytes(*tag), lang.as_ref());
                    let a: Vec<FamilyId> = theirs.fallback_families(key).collect();
                    let a: Vec<String> = a.iter().filter_map(|f| theirs.family_name(*f).map(str::to_owned)).collect();
                    let b: Vec<String> = ours.fallbacks(key).iter().filter_map(|f| ours.family(*f)).map(|f| f.name().to_owned()).collect();
                    assert_eq!(a, b, "{tag:?} {lang:?}");
                }
            }
        }

        #[test]
        fn has_the_families_of_core_text() {
            let ours = Installed::new();
            let listed = lean_sys::font_families();
            assert!(listed.len() > 100, "{}", listed.len());
            let missing: Vec<&String> = listed.iter().filter(|n| ours.by_name(n).is_none()).collect();
            // Their outlines are in a table that nothing here can draw.
            let known = |n: &&String| n.starts_with("PingFang");
            assert!(missing.iter().all(known), "{missing:?}");
        }

        /// A face with some tables that say nothing and with family names in
        /// the same place. `base` is where it will be in the file.
        fn made(base: usize, tables: usize, names: usize, text: &str) -> Vec<u8> {
            let text: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
            let mut name = Vec::new();
            let mut number = |v: usize| name.extend((v as u16).to_be_bytes());
            [0, names + 1, 6 + 12 * (names + 1)].into_iter().for_each(&mut number);
            for i in 0..=names {
                let id = if i == names { 6 } else { 1 };
                [3, 1, 0x0409 + i, id, text.len(), 0].into_iter().for_each(&mut number);
            }
            name.extend(text);
            let mut out = vec![0, 1, 0, 0];
            out.extend((tables as u16).to_be_bytes());
            out.extend([0; 6]);
            let end = (base + 12 + 16 * tables) as u32;
            for i in 1..=tables {
                let last = i == tables;
                let tag = if last { *b"name" } else { (i as u32).to_be_bytes() };
                out.extend(tag);
                out.extend([0; 4]);
                out.extend(end.to_be_bytes());
                out.extend(if last { name.len() as u32 } else { 0 }.to_be_bytes());
            }
            out.extend(name);
            out
        }

        fn names_in(name: &str, bytes: &[u8]) -> Faces {
            let path = std::env::temp_dir().join(format!("lean-paint-{name}-{}", std::process::id()));
            std::fs::write(&path, bytes).expect("written");
            let found = faces(&path, &mut Vec::new());
            std::fs::remove_file(&path).expect("removed");
            found.expect("a font")
        }

        fn collection(places: impl ExactSizeIterator<Item = usize>) -> Vec<u8> {
            let mut out = b"ttcf\0\x01\0\0".to_vec();
            out.extend((places.len() as u32).to_be_bytes());
            places.for_each(|p| out.extend((p as u32).to_be_bytes()));
            out
        }

        #[test]
        fn many_tables_and_many_faces_are_found() {
            for tables in [1, 64, 65, 300] {
                assert_eq!(names_in("tables", &made(0, tables, 1, "Some")), [["Some"]], "{tables}");
            }
            let count = 3000;
            let top = 12 + 4 * count;
            let size = made(0, 3, 1, "Face 0000").len();
            let mut file = collection((0..count).map(|i| top + i * size));
            for i in 0..count {
                file.extend(made(file.len(), 3, 1, &format!("Face {i:04}")));
            }
            let found = names_in("faces", &file);
            assert_eq!(found.len(), count);
            assert!(found.iter().enumerate().all(|(i, f)| *f == [format!("Face {i:04}")]));
        }

        #[test]
        fn names_in_the_same_place_end_soon() {
            // 5000 names of 60 KB each would be 300 MB, and that per face.
            let long = "x".repeat(30_000);
            let mut file = collection([4096; 1000].into_iter());
            file.resize(4096, 0);
            file.extend(made(4096, 2, 5000, &long));
            let start = std::time::Instant::now();
            let found = names_in("long", &file);
            assert!(start.elapsed().as_secs() < 10, "{:?}", start.elapsed());
            assert!(!found.is_empty() && found.len() < 10, "{}", found.len());
            assert!(found.iter().all(|f| f.len() == 1 && f[0] == long));
            // A count that is not true.
            let mut file = collection([4096; 1000].into_iter());
            file[8..12].fill(255);
            assert!(names_in("count", &file).is_empty());
        }

        #[test]
        fn missing_and_broken_files() {
            let fonts = Installed::of(vec!["/nowhere/a.ttf".into(), "/etc/hosts".into(), "/dev/null".into()]);
            assert!(fonts.any().is_none());
            assert!(fonts.generic(GenericFamily::Serif).is_empty());
            assert!(fonts.by_name("No Such Family At All").is_none());
            assert!(fonts.by_name("").is_none());
        }

        #[test]
        fn cut_off_fonts_do_not_panic() {
            let dir = std::env::temp_dir().join(format!("lean-paint-installed-{}", std::process::id()));
            std::fs::create_dir_all(&dir).expect("a directory");
            let whole = std::fs::read("/System/Library/Fonts/Helvetica.ttc").expect("installed");
            for len in [0, 3, 4, 11, 12, 16, 40, 200, 4095, 4096, 5000, 100_000] {
                let path = dir.join(format!("{len}.ttc"));
                std::fs::write(&path, &whole[..len.min(whole.len())]).expect("written");
                let _ = Installed::of(vec![path]).any();
            }
            std::fs::remove_dir_all(&dir).expect("removed");
        }
    }
}
