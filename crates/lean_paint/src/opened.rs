//! The fonts of the system, found and opened once for the whole process.
//!
//! Every page has its own [`FontContext`](crate::FontContext). What they would
//! all find out again is here: the index of the installed fonts, which of them
//! has a script, the parsed files and the shaping plans. Files are mapped, not
//! read. A face stays open while a context uses it, and some more stay for the
//! next page; [`release`] closes those.

use crate::features::FontFeature;
use crate::installed::Installed;
use fontique::{Blob, FallbackKey, FamilyId, FamilyInfo, FontInfo, GenericFamily, SourceKind};
use harfrust::ShapePlan;
use skrifa::Font;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};

/// Faces kept open at once, apart from those that contexts still use.
const MAX_FACES: usize = 96;
/// Bytes of the files they are in.
const MAX_BYTES: usize = 384 << 20;
/// Shaping plans kept per face: one for each script, language and direction.
pub(crate) const MAX_PLANS: usize = 32;
/// Numbers of faces given out before starting over.
const MAX_NUMBERS: usize = 4096;

/// Axis settings as tag and `f32` bits.
pub(crate) type Axes = Vec<([u8; 4], u32)>;

/// A parsed font file at some axis settings.
pub(crate) struct Face {
    pub font: Font,
    /// Size of the file, or 0 if that is counted elsewhere.
    pub bytes: usize,
    pub known: Mutex<Known>,
}

/// A shaping plan and the features it is for: some of our own as bits, and
/// those that the page set by hand.
#[derive(Clone)]
pub(crate) struct Plan {
    pub usual: u8,
    pub own: Box<[FontFeature]>,
    pub plan: Arc<ShapePlan>,
}

/// What was found out about a face.
#[derive(Default)]
pub(crate) struct Known {
    /// Recently made shaping plans with their features, oldest first.
    pub plans: Vec<Plan>,
    /// Characters and whether they have another form in vertical lines.
    pub vertical: HashMap<char, bool>,
}

impl Face {
    pub fn new(font: Font, axes: &Axes, bytes: usize) -> Arc<Self> {
        let font = match axes.is_empty() {
            true => font,
            false => {
                let set = axes
                    .iter()
                    .map(|(tag, v)| (skrifa::Tag::new(tag), f32::from_bits(*v)));
                font.instance_builder().variations(set).build()
            }
        };
        Arc::new(Self {
            font,
            bytes,
            known: Mutex::default(),
        })
    }

    pub fn known(&self) -> MutexGuard<'_, Known> {
        self.known.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// A file, the face in it, and its axis settings.
type FaceKey = (u64, u32, Axes);

struct Open {
    face: Arc<Face>,
    used: u64,
}

/// A font file.
struct Source {
    number: u64,
    /// Two faces of one file map it once, and closing them really unmaps it.
    data: Weak<Blob<u8>>,
}

/// What is open. The lock is held for no file and no search.
#[derive(Default)]
struct Fonts {
    sources: HashMap<Arc<Path>, Source>,
    faces: HashMap<FaceKey, Open>,
    clock: u64,
    /// The number of a face with its synthesised settings.
    numbers: HashMap<(FaceKey, bool, i8), u32>,
}

static FONTS: Mutex<Option<Fonts>> = Mutex::new(None);

fn with<T>(f: impl FnOnce(&mut Fonts) -> T) -> T {
    let mut fonts = FONTS.lock().unwrap_or_else(|e| e.into_inner());
    f(fonts.get_or_insert_default())
}

/// The index of the installed fonts. The first one to ask makes it, and only
/// those who need it wait for that.
fn installed() -> &'static Installed {
    static INSTALLED: OnceLock<Installed> = OnceLock::new();
    INSTALLED.get_or_init(Installed::new)
}

/// Starts to find out which fonts are installed and returns at once. That
/// takes some milliseconds on another thread, while a program waits for the
/// network. Not needed: the first text finds out if nobody has. It can be
/// called at any time, by any thread and more than once.
pub fn find_fonts() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        let search = std::thread::Builder::new().name("lean-fonts".into());
        // Without a thread, it is done when it is needed.
        drop(search.spawn(|| {
            installed();
        }));
    });
}

/// The installed family with a name, whatever its case.
pub(crate) fn by_name(name: &str) -> Option<FamilyId> {
    installed().by_name(name)
}

/// The faces of an installed family.
pub(crate) fn family(id: FamilyId) -> Option<FamilyInfo> {
    installed().family(id)
}

/// The installed families for a generic one.
pub(crate) fn generic(family: GenericFamily) -> Vec<FamilyId> {
    installed().generic(family)
}

/// Any installed family.
pub(crate) fn any() -> Option<FamilyId> {
    installed().any()
}

/// Installed families with a script.
pub(crate) fn fallbacks(key: FallbackKey) -> Vec<FamilyId> {
    installed().fallbacks(key)
}

impl Fonts {
    /// Names a face by its file. `None` if it is in none, and so is not one of
    /// the system.
    fn key(&mut self, info: &FontInfo, axes: &Axes) -> Option<FaceKey> {
        let SourceKind::Path(path) = info.source().kind() else {
            return None;
        };
        let next = self.sources.len() as u64;
        let number = match self.sources.get(&**path) {
            Some(s) => s.number,
            None => {
                let data = Weak::new();
                self.sources.insert(path.clone(), Source { number: next, data });
                next
            }
        };
        Some((number, info.index(), axes.clone()))
    }

    /// The file of a face, if it is mapped.
    fn mapped(&self, info: &FontInfo) -> Option<Arc<Blob<u8>>> {
        let SourceKind::Path(path) = info.source().kind() else {
            return None;
        };
        self.sources.get(&**path)?.data.upgrade()
    }

    /// Keeps the file of a face, unless another thread was faster.
    fn map(&mut self, info: &FontInfo, data: Arc<Blob<u8>>) -> Arc<Blob<u8>> {
        if let Some(known) = self.mapped(info) {
            return known;
        }
        if let SourceKind::Path(path) = info.source().kind() {
            if let Some(source) = self.sources.get_mut(&**path) {
                source.data = Arc::downgrade(&data);
            }
        }
        data
    }

    /// The face with a key, if it is open.
    fn face(&mut self, key: &FaceKey) -> Option<Arc<Face>> {
        self.clock += 1;
        let open = self.faces.get_mut(key)?;
        open.used = self.clock;
        Some(open.face.clone())
    }
}

/// Opens a face of the system, or finds it open. `None` if it is broken or is
/// none of the system's.
pub(crate) fn open(info: &FontInfo, axes: &Axes) -> Option<Arc<Face>> {
    let (key, face, data) = with(|f| {
        let key = f.key(info, axes)?;
        let face = f.face(&key);
        Some((key, face, f.mapped(info)))
    })?;
    if face.is_some() {
        return face;
    }
    // Others go on meanwhile. If two open the same face, the first one counts.
    let data = match data {
        Some(data) => data,
        None => {
            let new = Arc::new(info.load(None)?);
            with(|f| f.map(info, new))
        }
    };
    let bytes = data.len();
    let data: crate::fonts::FontBytes = data;
    let face = Face::new(Font::new(data, info.index())?, axes, bytes);
    with(|f| {
        if let Some(known) = f.face(&key) {
            return Some(known);
        }
        f.make_room(bytes);
        let used = f.clock;
        f.faces.insert(
            key,
            Open {
                face: face.clone(),
                used,
            },
        );
        Some(face)
    })
}

/// A number for a face with its settings that is the same for all contexts, so
/// that its glyphs are only drawn once. `next` makes a new one.
pub(crate) fn number(
    info: &FontInfo,
    axes: &Axes,
    embolden: bool,
    skew: i8,
    next: impl FnOnce() -> u32,
) -> Option<u32> {
    with(|f| {
        let key = (f.key(info, axes)?, embolden, skew);
        if f.numbers.len() >= MAX_NUMBERS {
            f.numbers.clear();
        }
        Some(*f.numbers.entry(key).or_insert_with(next))
    })
}

/// Closes the faces that no context uses. Returns the bytes of their files.
pub(crate) fn release() -> usize {
    let mut fonts = FONTS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(fonts) = &mut *fonts else {
        return 0;
    };
    let before = fonts.bytes();
    fonts.faces.retain(|_, o| Arc::strong_count(&o.face) > 1);
    fonts.faces.shrink_to_fit();
    before - fonts.bytes()
}

impl Fonts {
    /// Bytes of the open files. Faces in the same file count once.
    fn bytes(&self) -> usize {
        let mut files: Vec<(u64, usize)> = Vec::with_capacity(self.faces.len());
        files.extend(self.faces.iter().map(|(k, o)| (k.0, o.face.bytes)));
        files.sort_unstable();
        files.dedup();
        files.iter().map(|f| f.1).sum()
    }

    fn make_room(&mut self, incoming: usize) {
        while self.faces.len() >= MAX_FACES || self.bytes() + incoming > MAX_BYTES {
            let oldest = self.faces.iter().min_by_key(|(_, o)| o.used);
            let Some(key) = oldest.map(|(k, _)| k.clone()) else {
                return;
            };
            self.faces.remove(&key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn faces_are_open_once() {
        let id = by_name("Helvetica").expect("installed");
        let family = family(id).expect("installed");
        let info = &family.fonts()[0];
        let none = Axes::new();
        let a = open(info, &none).expect("a font");
        let b = open(info, &none).expect("a font");
        assert!(Arc::ptr_eq(&a, &b));
        assert!(a.bytes > 0);
        // It is in use, so it stays.
        release();
        assert!(Arc::ptr_eq(&a, &open(info, &none).expect("a font")));
        let n = |skew| number(info, &none, false, skew, || 1000 + u32::from(skew as u8));
        assert_eq!((n(0), n(1), n(0)), (Some(1000), Some(1001), Some(1000)));
    }

    #[test]
    fn threads_share_what_they_open() {
        find_fonts();
        find_fonts();
        let axes = vec![(*b"wght", 512f32.to_bits())];
        let open_it = || {
            let family = by_name("Times").and_then(family).expect("installed");
            let info = &family.fonts()[0];
            (open(info, &axes).expect("a font"), open(info, &Axes::new()).expect("a font"))
        };
        let all = std::thread::scope(|s| {
            let threads: Vec<_> = (0..8).map(|_| s.spawn(open_it)).collect();
            threads.into_iter().map(|t| t.join().expect("no panic")).collect::<Vec<_>>()
        });
        for (a, b) in &all {
            assert!(Arc::ptr_eq(a, &all[0].0) && Arc::ptr_eq(b, &all[0].1));
        }
    }
}
