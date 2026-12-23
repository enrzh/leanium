//! Which fonts are installed.
//!
//! On macOS, asking the system for all of them takes 25 to 40 ms and 3 MB, a
//! multiple of what a small page needs for everything else. So this module
//! only reads the names in the files of the font directories, on a few
//! threads; what a family has to offer is found out when a page names it.
//! Families in other places, such as those activated by a program, are asked
//! for by name. Other systems have their own index.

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
pub(crate) struct Installed(Collection);

#[cfg(not(target_os = "macos"))]
impl Installed {
    pub fn new() -> Self {
        Self(Collection::new(CollectionOptions {
            shared: false,
            system_fonts: true,
        }))
    }

    pub fn by_name(&mut self, name: &str) -> Option<FamilyId> {
        self.0.family_id(name)
    }

    pub fn family(&mut self, id: FamilyId) -> Option<FamilyInfo> {
        self.0.family(id)
    }

    pub fn generic(&mut self, family: GenericFamily) -> Vec<FamilyId> {
        self.0.generic_families(family).collect()
    }

    pub fn fallbacks(&mut self, key: FallbackKey) -> Vec<FamilyId> {
        self.0.fallback_families(key).collect()
    }

    pub fn any(&mut self) -> Option<FamilyId> {
        self.0.family_ids().next()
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
    use std::thread;

    /// Threads that read names.
    const READERS: usize = 4;
    /// Directories in directories that are looked at.
    const MAX_DEPTH: usize = 8;
    /// Most faces of a file, and most bytes of the names of a face.
    const MAX_FACES: u32 = 1024;
    const MAX_NAMES: usize = 1 << 20;
    /// Names that are not installed, kept before starting over.
    const MAX_MISSING: usize = 1024;

    /// A family in the font directories.
    struct Family {
        name: Box<str>,
        /// Numbers of its files, in order.
        files: Vec<u16>,
        found: Found,
    }

    /// The faces of a family.
    #[derive(Clone, Copy)]
    enum Found {
        NotYet,
        Broken,
        Id(FamilyId),
    }

    pub(crate) struct Installed {
        files: Vec<PathBuf>,
        families: Vec<Family>,
        /// Families by all of their names, in lower case.
        names: HashMap<Box<str>, u16>,
        /// Those not in the font directories, by lowercase name.
        elsewhere: HashMap<Box<str>, Option<FamilyId>>,
        opened: HashMap<FamilyId, FamilyInfo, QuickState>,
        fallbacks: HashMap<FallbackKey, Option<FamilyId>>,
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
            files.truncate(usize::from(u16::MAX));
            Self::of(files)
        }

        fn of(files: Vec<PathBuf>) -> Self {
            let mut families: Vec<Family> = Vec::new();
            let mut names: HashMap<Box<str>, u16> = HashMap::new();
            for (file, faces) in read_all(&files) {
                for mut face in faces {
                    let first = face.remove(0);
                    let key = lower(&first);
                    let family = match names.get(&key) {
                        Some(f) => *f,
                        None => {
                            let number = families.len() as u16;
                            families.push(Family {
                                name: first.into(),
                                files: Vec::new(),
                                found: Found::NotYet,
                            });
                            names.insert(key, number);
                            number
                        }
                    };
                    for alias in face {
                        names.entry(lower(&alias)).or_insert(family);
                    }
                    let own = &mut families[usize::from(family)].files;
                    if own.last() != Some(&file) {
                        own.push(file);
                    }
                }
            }
            Self {
                files,
                families,
                names,
                elsewhere: HashMap::new(),
                opened: HashMap::default(),
                fallbacks: HashMap::new(),
            }
        }

        /// The family with a name, whatever its case.
        pub fn by_name(&mut self, name: &str) -> Option<FamilyId> {
            let key = lower(name);
            if let Some(family) = self.names.get(&key) {
                return self.open(usize::from(*family));
            }
            if let Some(known) = self.elsewhere.get(&key) {
                return *known;
            }
            let found = self.from_files(&lean_sys::font_files(name), name);
            if self.elsewhere.len() >= MAX_MISSING {
                self.elsewhere.retain(|_, id| id.is_some());
            }
            self.elsewhere.insert(key, found);
            found
        }

        fn open(&mut self, family: usize) -> Option<FamilyId> {
            let f = self.families.get(family)?;
            match f.found {
                Found::Id(id) => return Some(id),
                Found::Broken => return None,
                Found::NotYet => {}
            }
            let files: Vec<&Path> = f.files.iter().filter_map(|n| self.files.get(usize::from(*n))).map(|p| &**p).collect();
            let info = load(&files, &f.name);
            let id = info.map(|i| self.keep(i));
            self.families[family].found = id.map_or(Found::Broken, Found::Id);
            id
        }

        fn keep(&mut self, info: FamilyInfo) -> FamilyId {
            let id = info.id();
            self.opened.insert(id, info);
            id
        }

        /// A family of which the system told the files. They may call it
        /// something else first.
        fn from_files(&mut self, files: &[PathBuf], name: &str) -> Option<FamilyId> {
            if files.is_empty() {
                return None;
            }
            let info = load(files, name).or_else(|| {
                let there = Self::of(files.to_vec());
                let family = there.names.get(&lower(name))?;
                load(files, &there.families.get(usize::from(*family))?.name)
            })?;
            Some(self.keep(info))
        }

        pub fn family(&self, id: FamilyId) -> Option<FamilyInfo> {
            self.opened.get(&id).cloned()
        }

        pub fn generic(&mut self, family: GenericFamily) -> Vec<FamilyId> {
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
            // These are in the font directories, or not there at all.
            let known = names.iter().filter_map(|n| self.names.get(&lower(n)).copied());
            let known: Vec<u16> = known.collect();
            known.into_iter().filter_map(|f| self.open(usize::from(f))).collect()
        }

        /// The family that the system uses for a script.
        pub fn fallbacks(&mut self, key: FallbackKey) -> Vec<FamilyId> {
            let known = match self.fallbacks.get(&key) {
                Some(known) => *known,
                None => {
                    let found = self.fallback(&key);
                    self.fallbacks.insert(key, found);
                    found
                }
            };
            known.into_iter().collect()
        }

        fn fallback(&mut self, key: &FallbackKey) -> Option<FamilyId> {
            let script = key.script();
            let (name, files) = lean_sys::fallback_font(script.sample()?, key.locale_str())?;
            let known = self.names.get(&lower(&name)).copied();
            let found = known.and_then(|f| self.open(usize::from(f)));
            if let Some(id) = found.or_else(|| self.from_files(&files, &name)) {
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
        pub fn any(&mut self) -> Option<FamilyId> {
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

    fn load(files: &[impl AsRef<Path>], name: &str) -> Option<FamilyInfo> {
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
    fn read_all(files: &[PathBuf]) -> Vec<(u16, Faces)> {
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
                    out.push((n as u16, faces));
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

    /// Reads what it needs of a file with few calls: a mapped file costs more.
    fn faces(path: &Path, buffer: &mut Vec<u8>) -> Option<Faces> {
        let file = File::open(path).ok()?;
        let mut head = [0u8; 4096];
        let len = file.read_at(&mut head, 0).ok()?;
        let head = &head[..len];
        let mut out = Vec::new();
        if head.get(..4)? != b"ttcf" {
            out.extend(names(&file, head, 0, buffer));
            return Some(out);
        }
        for i in 0..be32(head, 8)?.min(MAX_FACES) {
            let Some(at) = be32(head, 12 + 4 * i as usize) else {
                break;
            };
            out.extend(names(&file, head, at, buffer));
        }
        Some(out)
    }

    /// The names of the face whose table directory is at `at`.
    fn names(file: &File, head: &[u8], at: u32, buffer: &mut Vec<u8>) -> Option<Vec<String>> {
        let mut far = [0u8; 12 + 16 * 64];
        let directory = match head.get(at as usize..) {
            Some(d) if d.len() >= far.len() => d,
            _ => {
                let len = file.read_at(&mut far, at.into()).ok()?;
                &far[..len]
            }
        };
        if !matches!(directory.get(..4)?, [0, 1, 0, 0] | b"OTTO" | b"true") {
            return None;
        }
        let tables = usize::from(u16::from_be_bytes([directory[4], *directory.get(5)?]));
        let mut place = None;
        for record in directory.get(12..)?.chunks_exact(16).take(tables) {
            match &record[..4] {
                // Outlines that nothing here can draw.
                b"hvgl" => return None,
                b"name" => place = Some((be32(record, 8)?, be32(record, 12)? as usize)),
                _ => {}
            }
        }
        let (offset, len) = place.filter(|p| p.1 <= MAX_NAMES)?;
        let near = head.get(offset as usize..).and_then(|d| d.get(..len));
        let data = match near {
            Some(d) => d,
            None => {
                buffer.resize(len, 0);
                file.read_exact_at(buffer, offset.into()).ok()?;
                buffer
            }
        };
        let table = Name::read(FontData::new(data)).ok()?;
        let of = |id| all_names(&table, id);
        let found = of(NameId::TYPOGRAPHIC_FAMILY_NAME).or_else(|| of(NameId::FAMILY_NAME))?;
        // Faces without this name are not usable elsewhere, either.
        table.name_record().iter().any(|r| r.name_id() == NameId::POSTSCRIPT_NAME).then_some(found)
    }

    /// All names of a kind that are not empty, the English one or else the
    /// first one in front.
    fn all_names(table: &Name, id: NameId) -> Option<Vec<String>> {
        let records: Vec<&NameRecord> = table.name_record().iter().filter(|r| r.name_id() == id).collect();
        let english = records.iter().position(|r| r.language_id() == 0x0409);
        let main = english.or_else(|| records.iter().position(|r| r.language_id() == 0)).unwrap_or(0);
        let text = |r: &NameRecord| -> Option<String> {
            let text: String = r.string(table.string_data()).ok()?.chars().collect();
            (!text.is_empty()).then_some(text)
        };
        let mut out: Vec<String> = Vec::with_capacity(records.len());
        out.extend(records.get(main).and_then(|r| text(r)));
        for (i, r) in records.iter().enumerate() {
            if let Some(name) = text(r).filter(|n| i != main && !out.contains(n)) {
                out.push(name);
            }
        }
        (!out.is_empty()).then_some(out)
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
            let mut ours = Installed::new();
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
            let mut ours = Installed::new();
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
        fn missing_and_broken_files() {
            let mut fonts = Installed::of(vec!["/nowhere/a.ttf".into(), "/etc/hosts".into(), "/dev/null".into()]);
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
