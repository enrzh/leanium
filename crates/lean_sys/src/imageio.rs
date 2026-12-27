//! AVIF pictures, read by ImageIO. The system parses the file in this
//! process, so only `leanium-decode` calls this, behind its fence. The browser
//! goes through `lean_decode`, after a look at the header.

use crate::PageVec;

/// Whether the system reads AVIF: macOS does from 13 on. Every page asks, and only what
/// decodes has to start ImageIO, which takes 160 KB of each process.
pub fn reads_avif() -> bool {
    static READS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *READS.get_or_init(|| crate::aac::macos().is_some_and(|v| v >= 13))
}

/// The first picture of an AVIF file, turned and cut as the file says, drawn
/// at `width` by `height`: premultiplied RGBA in sRGB, row by row from the
/// top. `None` for files of other types, pictures of more than `most` pixels,
/// and on systems other than macOS. Damaged picture data may come out clear.
pub fn decode_avif(data: &[u8], width: u32, height: u32, most: u64) -> Option<PageVec<u8>> {
    let area = u64::from(width).checked_mul(u64::from(height))?;
    if area == 0 || area > most {
        return None;
    }
    imp::decode_avif(data, width, height, most)
}

#[cfg(not(target_os = "macos"))]
mod imp {
    pub fn decode_avif(_: &[u8], _: u32, _: u32, _: u64) -> Option<crate::PageVec<u8>> {
        None
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use crate::PageVec;
    use std::ffi::c_void;
    use std::ptr::{null, NonNull};

    type Ref = *const c_void;

    #[cfg(test)]
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Range {
        location: isize,
        length: isize,
    }

    /// A `CGRect`: the origin and the size.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Rect {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
    }

    /// Only its address is used.
    #[repr(C)]
    struct Callbacks {
        _opaque: [u8; 0],
    }

    const UTF8: u32 = 0x0800_0100;
    const NUMBER_SINT64: isize = 4;
    /// `kCGImageAlphaPremultipliedLast | kCGBitmapByteOrder32Big`: the bytes
    /// are red, green, blue, alpha.
    const RGBA: u32 = 1 | (4 << 12);
    const HIGH_QUALITY: i32 = 3;

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFBooleanTrue: Ref;
        static kCFBooleanFalse: Ref;
        static kCFTypeDictionaryKeyCallBacks: Callbacks;
        static kCFTypeDictionaryValueCallBacks: Callbacks;
        fn CFRelease(object: Ref);
        fn CFEqual(one: Ref, other: Ref) -> u8;
        #[cfg(test)]
        fn CFArrayGetCount(array: Ref) -> isize;
        #[cfg(test)]
        fn CFArrayContainsValue(array: Ref, range: Range, value: Ref) -> u8;
        fn CFDataCreate(allocator: Ref, bytes: *const u8, len: isize) -> Ref;
        fn CFStringCreateWithBytes(allocator: Ref, bytes: *const u8, len: isize, encoding: u32, external: u8) -> Ref;
        fn CFNumberCreate(allocator: Ref, kind: isize, value: *const c_void) -> Ref;
        fn CFNumberGetValue(number: Ref, kind: isize, value: *mut c_void) -> u8;
        fn CFDictionaryGetValue(dictionary: Ref, key: Ref) -> Ref;
        fn CFDictionaryCreate(
            allocator: Ref,
            keys: *const Ref,
            values: *const Ref,
            count: isize,
            key_callbacks: *const Callbacks,
            value_callbacks: *const Callbacks,
        ) -> Ref;
    }

    #[link(name = "ImageIO", kind = "framework")]
    extern "C" {
        static kCGImageSourceShouldCache: Ref;
        static kCGImageSourceCreateThumbnailFromImageAlways: Ref;
        static kCGImageSourceCreateThumbnailWithTransform: Ref;
        static kCGImageSourceThumbnailMaxPixelSize: Ref;
        static kCGImagePropertyPixelWidth: Ref;
        static kCGImagePropertyPixelHeight: Ref;
        #[cfg(test)]
        fn CGImageSourceCopyTypeIdentifiers() -> Ref;
        fn CGImageSourceCreateWithData(data: Ref, options: Ref) -> Ref;
        fn CGImageSourceGetType(source: Ref) -> Ref;
        fn CGImageSourceGetPrimaryImageIndex(source: Ref) -> usize;
        fn CGImageSourceCopyPropertiesAtIndex(source: Ref, index: usize, options: Ref) -> Ref;
        fn CGImageSourceCreateThumbnailAtIndex(source: Ref, index: usize, options: Ref) -> Ref;
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        static kCGColorSpaceSRGB: Ref;
        fn CGColorSpaceCreateWithName(name: Ref) -> Ref;
        fn CGBitmapContextCreate(
            data: *mut u8,
            width: usize,
            height: usize,
            bits_per_component: usize,
            bytes_per_row: usize,
            space: Ref,
            info: u32,
        ) -> Ref;
        fn CGContextSetInterpolationQuality(context: Ref, quality: i32);
        fn CGContextDrawImage(context: Ref, rect: Rect, image: Ref);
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

    /// The type identifier of AVIF files.
    fn avif_type() -> Option<Owned> {
        let name = "public.avif";
        // SAFETY: the pointer and the length are those of `name`, which is
        // UTF-8; the string is a copy.
        unsafe { Owned::new(CFStringCreateWithBytes(null(), name.as_ptr(), name.len() as isize, UTF8, 0)) }
    }

    fn dictionary(entries: &[(Ref, Ref)]) -> Option<Owned> {
        let keys: Vec<Ref> = entries.iter().map(|e| e.0).collect();
        let values: Vec<Ref> = entries.iter().map(|e| e.1).collect();
        // SAFETY: both arrays have `len` objects, which the callbacks for
        // objects retain.
        unsafe {
            Owned::new(CFDictionaryCreate(
                null(),
                keys.as_ptr(),
                values.as_ptr(),
                entries.len() as isize,
                &raw const kCFTypeDictionaryKeyCallBacks,
                &raw const kCFTypeDictionaryValueCallBacks,
            ))
        }
    }

    /// What the system says itself.
    #[cfg(test)]
    pub fn reads_avif() -> bool {
        objc2::rc::autoreleasepool(|_| {
            let Some(avif) = avif_type() else {
                return false;
            };
            // SAFETY: the call returns null or an array to be released; the
            // range is all of it, and `avif` is alive.
            unsafe {
                let Some(types) = Owned::new(CGImageSourceCopyTypeIdentifiers()) else {
                    return false;
                };
                let all = Range { location: 0, length: CFArrayGetCount(types.get()) };
                CFArrayContainsValue(types.get(), all, avif.get()) != 0
            }
        })
    }

    pub fn decode_avif(data: &[u8], width: u32, height: u32, most: u64) -> Option<PageVec<u8>> {
        // These threads have no pool of their own.
        objc2::rc::autoreleasepool(|_| draw(data, width, height, most))
    }

    fn draw(data: &[u8], width: u32, height: u32, most: u64) -> Option<PageVec<u8>> {
        let avif = avif_type()?;
        // SAFETY: the constants are objects of the frameworks that are linked.
        let no_cache = unsafe { dictionary(&[(kCGImageSourceShouldCache, kCFBooleanFalse)])? };
        // SAFETY: `CFDataCreate` copies the bytes of `data`, so nothing that
        // the system keeps points into it. The source is null or to be
        // released, and its type is a string that lives as long as it does.
        let source = unsafe {
            let copy = Owned::new(CFDataCreate(null(), data.as_ptr(), data.len() as isize))?;
            let source = Owned::new(CGImageSourceCreateWithData(copy.get(), no_cache.get()))?;
            let kind = CGImageSourceGetType(source.get());
            if kind.is_null() || CFEqual(kind, avif.get()) == 0 {
                return None;
            }
            source
        };
        // SAFETY: `source` is alive; the properties are null or a dictionary
        // to be released, whose values are numbers that live as long as it.
        let index = unsafe { CGImageSourceGetPrimaryImageIndex(source.get()) };
        // SAFETY: as above.
        unsafe {
            let properties = Owned::new(CGImageSourceCopyPropertiesAtIndex(source.get(), index, no_cache.get()))?;
            let side = |key: Ref| {
                let number = CFDictionaryGetValue(properties.get(), key);
                let mut value = 0i64;
                let read = !number.is_null() && CFNumberGetValue(number, NUMBER_SINT64, (&raw mut value).cast()) != 0;
                (read && value > 0).then_some(value as u64)
            };
            // What the system would decode must be what the caller allowed.
            if side(kCGImagePropertyPixelWidth)?.checked_mul(side(kCGImagePropertyPixelHeight)?)? > most {
                return None;
            }
        }
        let longest = i64::from(width.max(height));
        // SAFETY: the number is read from `longest`, of the named type.
        let longest = unsafe { Owned::new(CFNumberCreate(null(), NUMBER_SINT64, (&raw const longest).cast()))? };
        // SAFETY: the constants are objects of the frameworks that are linked.
        let options = unsafe {
            dictionary(&[
                (kCGImageSourceCreateThumbnailFromImageAlways, kCFBooleanTrue),
                // Turns and mirrors it.
                (kCGImageSourceCreateThumbnailWithTransform, kCFBooleanTrue),
                (kCGImageSourceThumbnailMaxPixelSize, longest.get()),
                (kCGImageSourceShouldCache, kCFBooleanFalse),
            ])?
        };
        let row = (width as usize).checked_mul(4)?;
        let mut out = PageVec::<u8>::zeroed(row.checked_mul(height as usize)?);
        // SAFETY: all objects are of the types the calls want and alive. The
        // context writes into `out`, which has `height` rows of `row` bytes
        // and is neither moved nor read until the context is gone at the end
        // of this block.
        unsafe {
            let image = Owned::new(CGImageSourceCreateThumbnailAtIndex(source.get(), index, options.get()))?;
            let space = Owned::new(CGColorSpaceCreateWithName(kCGColorSpaceSRGB))?;
            let context = Owned::new(CGBitmapContextCreate(
                out.as_mut_ptr(),
                width as usize,
                height as usize,
                8,
                row,
                space.get(),
                RGBA,
            ))?;
            CGContextSetInterpolationQuality(context.get(), HIGH_QUALITY);
            let all = Rect { x: 0.0, y: 0.0, width: width.into(), height: height.into() };
            CGContextDrawImage(context.get(), all, image.get());
        }
        Some(out)
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    #[test]
    fn the_version_says_what_the_system_says() {
        assert_eq!(super::reads_avif(), super::imp::reads_avif());
    }
}
