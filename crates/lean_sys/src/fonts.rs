//! What only the font service of the system knows: families installed in
//! unusual places, and the font for characters that the usual ones lack.

use std::path::PathBuf;

/// The files of an installed family, by name. This finds fonts that other
/// programs have activated or the system has downloaded, too. The first
/// question connects to the font service: 7 ms and 1 MB on macOS. Always
/// empty on other systems.
pub fn font_files(family: &str) -> Vec<PathBuf> {
    imp::font_files(family)
}

/// The family that the system shows `text` in, preferably one for `language`
/// (BCP 47), and its files. `None` on systems other than macOS.
pub fn fallback_font(text: &str, language: Option<&str>) -> Option<(String, Vec<PathBuf>)> {
    imp::fallback_font(text, language)
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use std::path::PathBuf;

    pub fn font_files(_: &str) -> Vec<PathBuf> {
        Vec::new()
    }

    pub fn fallback_font(_: &str, _: Option<&str>) -> Option<(String, Vec<PathBuf>)> {
        None
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::{c_void, OsStr};
    use std::os::unix::ffi::OsStrExt;
    use std::path::PathBuf;
    use std::ptr::{null, NonNull};

    type Ref = *const c_void;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Range {
        location: isize,
        length: isize,
    }

    /// Only its address is used.
    #[repr(C)]
    struct Callbacks {
        _opaque: [u8; 0],
    }

    const UTF8: u32 = 0x0800_0100;

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFTypeDictionaryKeyCallBacks: Callbacks;
        static kCFTypeDictionaryValueCallBacks: Callbacks;
        fn CFRelease(object: Ref);
        fn CFArrayGetCount(array: Ref) -> isize;
        fn CFArrayGetValueAtIndex(array: Ref, index: isize) -> Ref;
        fn CFDictionaryCreate(
            allocator: Ref,
            keys: *const Ref,
            values: *const Ref,
            count: isize,
            key_callbacks: *const Callbacks,
            value_callbacks: *const Callbacks,
        ) -> Ref;
        fn CFStringCreateWithBytes(allocator: Ref, bytes: *const u8, len: isize, encoding: u32, external: u8) -> Ref;
        fn CFStringGetLength(string: Ref) -> isize;
        fn CFStringGetBytes(
            string: Ref,
            range: Range,
            encoding: u32,
            loss_byte: u8,
            external: u8,
            buffer: *mut u8,
            size: isize,
            used: *mut isize,
        ) -> isize;
        fn CFURLGetFileSystemRepresentation(url: Ref, absolute: u8, buffer: *mut u8, size: isize) -> u8;
    }

    #[link(name = "CoreText", kind = "framework")]
    extern "C" {
        static kCTFontFamilyNameAttribute: Ref;
        static kCTFontURLAttribute: Ref;
        fn CTFontDescriptorCreateWithAttributes(attributes: Ref) -> Ref;
        fn CTFontDescriptorCreateMatchingFontDescriptors(descriptor: Ref, mandatory: Ref) -> Ref;
        fn CTFontDescriptorCopyAttribute(descriptor: Ref, attribute: Ref) -> Ref;
        fn CTFontCreateWithFontDescriptor(descriptor: Ref, size: f64, matrix: Ref) -> Ref;
        fn CTFontCreateForString(font: Ref, string: Ref, range: Range) -> Ref;
        fn CTFontCreateForStringWithLanguage(font: Ref, string: Ref, range: Range, language: Ref) -> Ref;
        fn CTFontCopyFamilyName(font: Ref) -> Ref;
    }

    /// An object of which this program holds one reference.
    struct Owned(NonNull<c_void>);

    impl Owned {
        /// # Safety
        /// `object` is null or a reference that the caller has to release.
        unsafe fn new(object: Ref) -> Option<Self> {
            NonNull::new(object.cast_mut()).map(Self)
        }

        fn get(&self) -> Ref {
            self.0.as_ptr()
        }
    }

    impl Drop for Owned {
        fn drop(&mut self) {
            // SAFETY: `new` got this reference, and it is given back once.
            unsafe { CFRelease(self.get()) }
        }
    }

    fn string(text: &str) -> Option<Owned> {
        // SAFETY: the pointer and the length are those of `text`, which is
        // UTF-8; the string is a copy.
        unsafe { Owned::new(CFStringCreateWithBytes(null(), text.as_ptr(), text.len() as isize, UTF8, 0)) }
    }

    /// The text of a `CFString`.
    fn text(string: &Owned) -> String {
        // SAFETY: `string` is a CFString. The first call only counts, the
        // second writes at most `size` bytes into a buffer of that size.
        unsafe {
            let range = Range { location: 0, length: CFStringGetLength(string.get()) };
            let mut size = 0;
            CFStringGetBytes(string.get(), range, UTF8, b'?', 0, std::ptr::null_mut(), 0, &mut size);
            let mut bytes = vec![0; size.max(0) as usize];
            CFStringGetBytes(string.get(), range, UTF8, b'?', 0, bytes.as_mut_ptr(), size, &mut size);
            bytes.truncate(size.max(0) as usize);
            String::from_utf8(bytes).unwrap_or_default()
        }
    }

    /// A descriptor with the family name, or with nothing.
    fn descriptor(family: Option<&Owned>) -> Option<Owned> {
        let values = [family.map_or(null(), Owned::get)];
        // SAFETY: the arrays hold as many entries as the count says, all of
        // them CFStrings, which the dictionary retains itself. The callbacks
        // are those for such objects.
        unsafe {
            let keys = [kCTFontFamilyNameAttribute];
            let attributes = Owned::new(CFDictionaryCreate(
                null(),
                keys.as_ptr(),
                values.as_ptr(),
                family.is_some().into(),
                &raw const kCFTypeDictionaryKeyCallBacks,
                &raw const kCFTypeDictionaryValueCallBacks,
            ))?;
            Owned::new(CTFontDescriptorCreateWithAttributes(attributes.get()))
        }
    }

    pub fn font_files(family: &str) -> Vec<PathBuf> {
        string(family).map(|f| files(&f)).unwrap_or_default()
    }

    fn files(family: &Owned) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let Some(wanted) = descriptor(Some(family)) else {
            return out;
        };
        // SAFETY: `wanted` is a descriptor; the result is null or an array of
        // descriptors that lives until the end of the block. Indices are below
        // its count. The attribute is null or a CFURL to release, and the
        // buffer is as large as the call is told.
        unsafe {
            let Some(found) = Owned::new(CTFontDescriptorCreateMatchingFontDescriptors(wanted.get(), null())) else {
                return out;
            };
            for i in 0..CFArrayGetCount(found.get()) {
                let one = CFArrayGetValueAtIndex(found.get(), i);
                let Some(url) = Owned::new(CTFontDescriptorCopyAttribute(one, kCTFontURLAttribute)) else {
                    continue;
                };
                let mut path = [0u8; libc::PATH_MAX as usize];
                if CFURLGetFileSystemRepresentation(url.get(), 1, path.as_mut_ptr(), path.len() as isize) != 0 {
                    let len = path.iter().position(|b| *b == 0).unwrap_or(path.len());
                    out.push(PathBuf::from(OsStr::from_bytes(&path[..len])));
                }
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    pub fn fallback_font(characters: &str, language: Option<&str>) -> Option<(String, Vec<PathBuf>)> {
        let characters = string(characters)?;
        let language = language.and_then(string);
        let any = descriptor(None)?;
        // SAFETY: all arguments are objects of the types the calls want, alive
        // until the end of the block, and the range is that of the string.
        // What the calls return is null or to be released.
        let family = unsafe {
            let base = Owned::new(CTFontCreateWithFontDescriptor(any.get(), 0.0, null()))?;
            let range = Range { location: 0, length: CFStringGetLength(characters.get()) };
            let font = Owned::new(match &language {
                Some(l) => CTFontCreateForStringWithLanguage(base.get(), characters.get(), range, l.get()),
                None => CTFontCreateForString(base.get(), characters.get(), range),
            })?;
            Owned::new(CTFontCopyFamilyName(font.get()))?
        };
        Some((text(&family), files(&family)))
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn families_have_files() {
        let files = font_files("Helvetica");
        assert!(files.iter().any(|f| f.ends_with("Helvetica.ttc")), "{files:?}");
        assert!(files.iter().all(|f| f.is_file()));
        assert!(font_files("No Such Family At All").is_empty());
        assert!(font_files("").is_empty());
        assert!(font_files("nul\0inside").is_empty());
    }

    #[test]
    fn characters_have_a_family() {
        let (thai, files) = fallback_font("ก", None).expect("a font");
        assert!(!thai.is_empty() && !files.is_empty(), "{thai:?} {files:?}");
        let (japanese, _) = fallback_font("漢", Some("ja")).expect("a font");
        assert!(japanese.contains("Hiragino"), "{japanese:?}");
        assert!(fallback_font("", None).is_some());
    }
}
