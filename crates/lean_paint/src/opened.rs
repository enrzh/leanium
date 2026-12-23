//! The fonts of the system, found and opened once for the whole process.
//!
//! Every page has its own [`FontContext`](crate::FontContext). What they would
//! all find out again is here: the index of the installed fonts, which of them
//! has a script, the parsed files and the shaping plans. Files are mapped, not
//! read. A face stays open while a context uses it, and some more stay for the
//! next page; [`release`] closes those.

use fontique::{
    Collection, CollectionOptions, FallbackKey, FamilyId, FontInfo, SourceCache,
    SourceCacheOptions, SourceKind,
};
use harfrust::ShapePlan;
use skrifa::Font;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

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

/// What was found out about a face.
#[derive(Default)]
pub(crate) struct Known {
    /// Recently made shaping plans with their features, oldest first.
    pub plans: Vec<(u8, Arc<ShapePlan>)>,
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

struct Fonts {
    collection: Collection,
    sources: SourceCache,
    faces: HashMap<FaceKey, Open>,
    clock: u64,
    /// The number of a face with its synthesised settings.
    numbers: HashMap<(FaceKey, bool, i8), u32>,
}

static FONTS: Mutex<Option<Fonts>> = Mutex::new(None);

fn with<T>(f: impl FnOnce(&mut Fonts) -> T) -> T {
    let mut fonts = FONTS.lock().unwrap_or_else(|e| e.into_inner());
    f(fonts.get_or_insert_with(|| Fonts {
        collection: Collection::new(CollectionOptions {
            shared: false,
            system_fonts: true,
        }),
        // The shared store holds weak references: two faces of one file map it
        // once, and closing them really unmaps it.
        sources: SourceCache::new(SourceCacheOptions { shared: true }),
        faces: HashMap::new(),
        clock: 0,
        numbers: HashMap::new(),
    }))
}

/// The installed fonts. Adding others to it changes nothing for anyone else.
pub(crate) fn collection() -> Collection {
    with(|f| f.collection.clone())
}

/// Installed families with a script.
pub(crate) fn fallbacks(key: FallbackKey) -> Vec<FamilyId> {
    with(|f| f.collection.fallback_families(key).collect())
}

fn key(info: &FontInfo, axes: &Axes) -> FaceKey {
    (info.source().id().to_u64(), info.index(), axes.clone())
}

/// Whether the face is in a file, and so one of the system.
fn is_installed(info: &FontInfo) -> bool {
    matches!(info.source().kind(), SourceKind::Path(_))
}

/// Opens a face of the system, or finds it open. `None` if it is broken or is
/// none of the system's.
pub(crate) fn open(info: &FontInfo, axes: &Axes) -> Option<Arc<Face>> {
    if !is_installed(info) {
        return None;
    }
    let key = key(info, axes);
    with(|f| {
        f.clock += 1;
        if let Some(open) = f.faces.get_mut(&key) {
            open.used = f.clock;
            return Some(open.face.clone());
        }
        let blob = info.load(Some(&mut f.sources));
        f.sources.prune(0, false);
        let blob = blob?;
        let bytes = blob.as_ref().len();
        let data: crate::fonts::FontBytes = Arc::new(blob);
        let face = Face::new(Font::new(data, info.index())?, axes, bytes);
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
    if !is_installed(info) {
        return None;
    }
    let key = (key(info, axes), embolden, skew);
    Some(with(|f| {
        if f.numbers.len() >= MAX_NUMBERS {
            f.numbers.clear();
        }
        *f.numbers.entry(key).or_insert_with(next)
    }))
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
        let mut fonts = collection();
        let id = fonts.family_id("Helvetica").expect("installed");
        let family = fonts.family(id).expect("installed");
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
}
