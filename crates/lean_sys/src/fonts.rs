//! What only the font service of the system knows.

/// The family that the system shows `text` in, preferably one for `language`
/// (BCP 47). `None` on systems other than macOS.
pub fn fallback_font(text: &str, language: Option<&str>) -> Option<String> {
    imp::fallback_font(text, language)
}

/// The names of all families that the system lists, without those it hides.
/// Slow: it starts the font service. Empty on systems other than macOS.
pub fn font_families() -> Vec<String> {
    imp::font_families()
}

#[cfg(not(target_os = "macos"))]
mod imp {
    pub fn font_families() -> Vec<String> {
        Vec::new()
    }

    pub fn fallback_font(_: &str, _: Option<&str>) -> Option<String> {
        None
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::c_void;
    use std::ptr::{null, NonNull};

    pub(super) mod hyphen;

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
        fn CFRetain(object: Ref) -> Ref;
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
    }

    #[link(name = "CoreText", kind = "framework")]
    extern "C" {
        fn CTFontDescriptorCreateWithAttributes(attributes: Ref) -> Ref;
        fn CTFontCreateWithFontDescriptor(descriptor: Ref, size: f64, matrix: Ref) -> Ref;
        fn CTFontCreateForString(font: Ref, string: Ref, range: Range) -> Ref;
        fn CTFontCreateForStringWithLanguage(font: Ref, string: Ref, range: Range, language: Ref) -> Ref;
        fn CTFontCopyFamilyName(font: Ref) -> Ref;
        fn CTFontManagerCopyAvailableFontFamilyNames() -> Ref;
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

    /// A descriptor that asks for nothing.
    fn any_font() -> Option<Owned> {
        // SAFETY: the dictionary is empty, so nothing is read from the null
        // pointers. The callbacks are those for objects.
        unsafe {
            let attributes = Owned::new(CFDictionaryCreate(
                null(),
                null(),
                null(),
                0,
                &raw const kCFTypeDictionaryKeyCallBacks,
                &raw const kCFTypeDictionaryValueCallBacks,
            ))?;
            Owned::new(CTFontDescriptorCreateWithAttributes(attributes.get()))
        }
    }

    pub fn font_families() -> Vec<String> {
        // SAFETY: the call returns null or an array of strings to be released.
        // The indices are those of the array, which lives as long as they are
        // used, and each string gets a reference of its own.
        unsafe {
            let Some(names) = Owned::new(CTFontManagerCopyAvailableFontFamilyNames()) else {
                return Vec::new();
            };
            let name = |i| Owned::new(CFRetain(CFArrayGetValueAtIndex(names.get(), i)));
            (0..CFArrayGetCount(names.get())).filter_map(name).map(|n| text(&n)).collect()
        }
    }

    pub fn fallback_font(characters: &str, language: Option<&str>) -> Option<String> {
        let characters = string(characters)?;
        let language = language.and_then(string);
        let any = any_font()?;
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
        Some(text(&family))
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn characters_have_a_family() {
        assert!(!fallback_font("ก", None).expect("a font").is_empty());
        let japanese = fallback_font("漢", Some("ja")).expect("a font");
        assert!(japanese.contains("Hiragino"), "{japanese:?}");
        assert!(fallback_font("", None).is_some());
    }
}

/// Append the byte offsets of dictionary breaks in a single short word.
/// Unsupported languages and systems without a dictionary add no points.
pub fn hyphenate(word: &str, language: &str, out: &mut Vec<u32>) {
    #[cfg(target_os = "macos")]
    if (4..=128).contains(&word.len()) && matches!(language, "en_US" | "en_GB" | "de_DE") {
        imp::hyphen::points(word, language, out);
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (word, language, out);
}
