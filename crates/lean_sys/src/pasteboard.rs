//! Pictures, markup and passwords for the pasteboard of macOS. Other text goes there through the tools
//! of the system.

/// Puts a PNG file on the general pasteboard, in place of what is there. For the main thread.
/// False if that has failed, or the program has not loaded AppKit, as one without windows.
#[cfg(target_os = "macos")]
pub fn copy_png(png: &[u8]) -> bool {
    formats::put(None, None, Some(png))
}

/// Puts text and the markup for it on the general pasteboard, in place of what is there. For the
/// main thread; false as with [`copy_png`].
#[cfg(target_os = "macos")]
pub fn copy_html(text: &str, html: &str) -> bool {
    formats::put(Some(text), Some(html), None)
}

/// The markup on the general pasteboard, unless it is longer than `most` bytes. For the main
/// thread.
#[cfg(target_os = "macos")]
pub fn pasted_html(most: usize) -> Option<String> {
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject};

    let board = AnyClass::get(c"NSPasteboard")?;
    objc2::rc::autoreleasepool(|_| {
        // SAFETY: the methods take and return what is named here, and the last one an `NSString`.
        let html: Option<Retained<AnyObject>> = unsafe {
            let board: Option<Retained<AnyObject>> = msg_send![board, generalPasteboard];
            let kind = crate::mac_app::string("public.html");
            msg_send![&*board?, stringForType: &*kind]
        };
        // SAFETY: it is an `NSString`.
        unsafe { utf8_of(&*html?, most) }
    })
}

/// All of a string, also what is behind a zero in it. `None` if it is empty, longer than `most`
/// bytes, or no UTF-8 can be made of it.
///
/// # Safety
///
/// `string` is an `NSString`.
#[cfg(target_os = "macos")]
unsafe fn utf8_of(string: &objc2::runtime::AnyObject, most: usize) -> Option<String> {
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;

    /// `NSUTF8StringEncoding`.
    const UTF8: usize = 4;
    // SAFETY: the methods are those of `NSString` and `NSData`, and take and return what is named
    // here. `bytes` points to `length` bytes, both of the same data. They cannot change and live
    // as long as that, which `data` holds until after they were copied. Without any,
    // `bytes` may be null, so that is not read.
    unsafe {
        let length: usize = msg_send![string, lengthOfBytesUsingEncoding: UTF8];
        if length == 0 || length > most {
            return None;
        }
        let data: Option<Retained<AnyObject>> = msg_send![string, dataUsingEncoding: UTF8];
        let data = data?;
        let length: usize = msg_send![&*data, length];
        let bytes: *const std::ffi::c_void = msg_send![&*data, bytes];
        if length == 0 || bytes.is_null() {
            return None;
        }
        let bytes = std::slice::from_raw_parts(bytes.cast::<u8>(), length);
        Some(String::from_utf8_lossy(bytes).into_owned())
    }
}

/// There is none.
#[cfg(not(target_os = "macos"))]
pub fn copy_html(_: &str, _: &str) -> bool {
    false
}

/// There is none.
#[cfg(not(target_os = "macos"))]
pub fn pasted_html(_: usize) -> Option<String> {
    None
}

/// Puts a password on the general pasteboard, in place of what is there. It does not go to other
/// devices, and is marked so that programs which keep what was copied leave it out. For the
/// main thread; false as with [`copy_png`].
#[cfg(target_os = "macos")]
pub fn copy_secret(text: &str) -> bool {
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject};

    /// `NSPasteboardContentsCurrentHostOnly`.
    const THIS_HOST: usize = 1;
    let Some(board) = AnyClass::get(c"NSPasteboard") else { return false };
    objc2::rc::autoreleasepool(|_| {
        // SAFETY: the methods take and return what is named here, and the strings live until
        // the pasteboard has copied them.
        unsafe {
            let board: Option<Retained<AnyObject>> = msg_send![board, generalPasteboard];
            let Some(board) = board else { return false };
            let _: isize = msg_send![&*board, prepareForNewContentsWithOptions: THIS_HOST];
            let (text, kind) = (crate::mac_app::string(text), crate::mac_app::string("public.utf8-plain-text"));
            let (none, mark) = (crate::mac_app::string(""), crate::mac_app::string("org.nspasteboard.ConcealedType"));
            let _: bool = msg_send![&*board, setString: &*none, forType: &*mark];
            msg_send![&*board, setString: &*text, forType: &*kind]
        }
    })
}

/// There is none.
#[cfg(not(target_os = "macos"))]
pub fn copy_secret(_: &str) -> bool {
    false
}

/// There is none.
#[cfg(not(target_os = "macos"))]
pub fn copy_png(_: &[u8]) -> bool {
    false
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    /// The pasteboard itself is that of the user.
    #[test]
    fn a_zero_does_not_end_a_string() {
        let of = |text: &str, most| {
            // SAFETY: an `NSString`.
            objc2::rc::autoreleasepool(|_| unsafe { utf8_of(&crate::mac_app::string(text), most) })
        };
        let html = "<b>a</b>\0<i>\u{e4}\u{1f600}</i>";
        assert_eq!(of(html, html.len()).as_deref(), Some(html));
        assert_eq!(of("\0", 9).as_deref(), Some("\0"));
        assert_eq!((of(html, html.len() - 1), of("", 9)), (None, None));
    }
}

/// A single snapshot. Local paths are for an explicit paste only.
#[derive(Clone, Default)]
pub struct PasteFormats {
    /// Plain text, including an explicitly empty string.
    pub text: Option<String>,
    /// HTML fragment.
    pub html: Option<String>,
    /// Image representation.
    pub png: Option<Vec<u8>>,
    /// An image awaiting conversion outside the window thread.
    pub tiff: Option<Vec<u8>>,
    /// Local files, never passed to script by path.
    pub paths: Vec<std::path::PathBuf>,
}

impl PasteFormats {
    /// Resolve a TIFF fallback on the thread processing the snapshot.
    pub fn convert_image(&mut self, _limit: usize) {
        #[cfg(target_os = "macos")]
        if let Some(tiff) = self.tiff.take() {
            self.png = formats::convert(&tiff, _limit);
        }
    }
}

/// No system pasteboard here.
#[cfg(not(target_os = "macos"))]
pub fn pasted_formats(_: usize, _: usize, _: usize) -> Option<PasteFormats> {
    None
}

/// No system pasteboard here.
#[cfg(not(target_os = "macos"))]
pub fn copy_formats(_: &PasteFormats) -> bool {
    false
}

#[cfg(target_os = "macos")]
mod formats {
    use super::{utf8_of, PasteFormats};
    use crate::mac_app::string;
    use objc2::msg_send;
    use objc2::rc::{autoreleasepool, Retained};
    use objc2::runtime::{AnyClass, AnyObject};

    type Object = Retained<AnyObject>;

    /// Write every representation of the item after a single clear.
    pub fn copy_formats(item: &PasteFormats) -> bool {
        put(
            item.text.as_deref(),
            item.html.as_deref(),
            item.png.as_deref(),
        )
    }

    pub(super) fn put(text: Option<&str>, html: Option<&str>, png: Option<&[u8]>) -> bool {
        let Some(class) = AnyClass::get(c"NSPasteboard") else {
            return false;
        };
        // SAFETY: selectors and arguments match NSPasteboard and NSData. NSData copies
        // the live slice. All objects stay retained through the corresponding calls.
        autoreleasepool(|_| unsafe {
            let board: Option<Object> = msg_send![class, generalPasteboard];
            let Some(board) = board else { return false };
            let Some(items) = AnyClass::get(c"NSPasteboardItem") else {
                return false;
            };
            let Some(array) = AnyClass::get(c"NSArray") else {
                return false;
            };
            let item: Object = msg_send![items, new];
            for (kind, value) in [("public.html", html), ("public.utf8-plain-text", text)] {
                if let Some(value) = value {
                    let ok: bool =
                        msg_send![&*item, setString: &*string(value), forType: &*string(kind)];
                    if !ok {
                        return false;
                    }
                }
            }
            if let Some(bytes) = png {
                let Some(data) = AnyClass::get(c"NSData") else {
                    return false;
                };
                let blob: Option<Object> = msg_send![data, dataWithBytes: bytes.as_ptr().cast::<std::ffi::c_void>(), length: bytes.len()];
                let Some(blob) = blob else { return false };
                let ok: bool = msg_send![&*item, setData: &*blob, forType: &*string("public.png")];
                if !ok {
                    return false;
                }
            }
            let prepared: Object = msg_send![array, arrayWithObject: &*item];
            let before: isize = msg_send![&*board, changeCount];
            let Some(old) = backup(&board, items) else {
                return false;
            };
            let current: isize = msg_send![&*board, changeCount];
            if before != current {
                return false;
            }
            let cleared: isize = msg_send![&*board, clearContents];
            publish(&*prepared, &*old, |values, restoring| {
                let current: isize = msg_send![&*board, changeCount];
                if current != cleared {
                    return false;
                }
                if restoring {
                    // A previous item may have been restricted to this Mac.
                    let count: usize = msg_send![values, count];
                    if count == 0 {
                        return true;
                    }
                    let _: isize = msg_send![&*board, prepareForNewContentsWithOptions: 1usize];
                }
                msg_send![&*board, writeObjects: values]
            })
        })
    }

    // Items obtained from a pasteboard belong to it. Materialize independent
    // copies before clearing, including representations unknown to the browser.
    unsafe fn backup(board: &AnyObject, class: &AnyClass) -> Option<Object> {
        // SAFETY: retained NSPasteboardItems, NSArray indices below count, and
        // immutable NSData values retained by setData:forType:.
        unsafe {
            let saved: Object = msg_send![AnyClass::get(c"NSMutableArray")?, array];
            let entries: Option<Object> = msg_send![board, pasteboardItems];
            let Some(entries) = entries else {
                return Some(saved);
            };
            let count: usize = msg_send![&*entries, count];
            if count > 64 {
                return None;
            }
            let mut left = 64usize << 20;
            for i in 0..count {
                let old: Object = msg_send![&*entries, objectAtIndex: i];
                let copy: Object = msg_send![class, new];
                let types: Object = msg_send![&*old, types];
                let n: usize = msg_send![&*types, count];
                if n > 64 {
                    return None;
                }
                for j in 0..n {
                    let kind: Object = msg_send![&*types, objectAtIndex: j];
                    let data: Option<Object> = msg_send![&*old, dataForType: &*kind];
                    let data = data?;
                    let length: usize = msg_send![&*data, length];
                    left = left.checked_sub(length)?;
                    let ok: bool = msg_send![&*copy, setData: &*data, forType: &*kind];
                    if !ok {
                        return None;
                    }
                }
                let _: () = msg_send![&*saved, addObject: &*copy];
            }
            Some(saved)
        }
    }

    fn publish<T>(new: &T, old: &T, mut write: impl FnMut(&T, bool) -> bool) -> bool {
        if write(new, false) {
            return true;
        }
        write(old, true);
        false
    }

    #[test]
    fn failed_publication_restores_previous_items() {
        let mut writes = Vec::new();
        assert!(!publish(&1, &2, |v, restoring| {
            writes.push((*v, restoring));
            *v == 2
        }));
        assert_eq!(writes, [(1, false), (2, true)]);
    }

    unsafe fn bytes(data: &AnyObject, limit: usize) -> Option<Vec<u8>> {
        // SAFETY: the retained NSData owns length bytes for this copy.
        unsafe {
            let length: usize = msg_send![data, length];
            let ptr: *const std::ffi::c_void = msg_send![data, bytes];
            if length == 0 || length > limit.min(isize::MAX as usize) || ptr.is_null() {
                return None;
            }
            Some(std::slice::from_raw_parts(ptr.cast::<u8>(), length).to_vec())
        }
    }

    pub(super) fn convert(raw: &[u8], limit: usize) -> Option<Vec<u8>> {
        if !super::tiff_fits(raw) {
            return None;
        }
        // SAFETY: NSData copies the slice. The bitmap is private to this worker.
        autoreleasepool(|_| unsafe {
            let data = AnyClass::get(c"NSData")?;
            let tiff: Option<Object> = msg_send![data, dataWithBytes: raw.as_ptr().cast::<std::ffi::c_void>(), length: raw.len()];
            let empty: objc2::rc::Allocated<AnyObject> =
                msg_send![AnyClass::get(c"NSBitmapImageRep")?, alloc];
            let rep: Option<Object> = msg_send![empty, initWithData: &*tiff?];
            let rep = rep?;
            let w: isize = msg_send![&*rep, pixelsWide];
            let h: isize = msg_send![&*rep, pixelsHigh];
            if w <= 0 || h <= 0 || w.checked_mul(h)? > 16 << 20 {
                return None;
            }
            let options: Object = msg_send![AnyClass::get(c"NSDictionary")?, dictionary];
            let png: Option<Object> =
                msg_send![&*rep, representationUsingType: 4usize, properties: &*options];
            bytes(&*png?, limit)
        })
    }

    /// Take one snapshot on the main thread. A change during a read invalidates it.
    pub fn pasted_formats(
        text_limit: usize,
        image_limit: usize,
        files: usize,
    ) -> Option<PasteFormats> {
        let class = AnyClass::get(c"NSPasteboard")?;
        // SAFETY: the board, its immutable array of items, NSStrings, URLs and
        // NSData are retained for the calls below. Array indexes are below count.
        autoreleasepool(|_| unsafe {
            let board: Option<Object> = msg_send![class, generalPasteboard];
            let board = board?;
            let before: isize = msg_send![&*board, changeCount];
            let mut item = PasteFormats::default();
            let entries: Option<Object> = msg_send![&*board, pasteboardItems];
            if let Some(entries) = entries {
                let count: usize = msg_send![&*entries, count];
                for i in 0..count.min(files.max(1)) {
                    let entry: Object = msg_send![&*entries, objectAtIndex: i];
                    let raw: Option<Object> =
                        msg_send![&*entry, stringForType: &*string("public.file-url")];
                    let Some(raw) = raw else { continue };
                    // Do not hand URL strings (or files) to navigator.clipboard.
                    if files == 0 {
                        return Some(item);
                    }
                    let value = utf8_of(&raw, 16384)?;
                    if !value.starts_with("file:///") || value.contains("%00") {
                        continue;
                    }
                    let url: Option<Object> =
                        msg_send![AnyClass::get(c"NSURL")?, URLWithString: &*raw];
                    let path: Option<Object> = msg_send![&*url?, path];
                    let path = std::path::PathBuf::from(utf8_of(&*path?, 4096)?);
                    if path.is_absolute() {
                        item.paths.push(path);
                    }
                }
            }
            if item.paths.is_empty() {
                let text = |kind: &str| {
                    let value: Option<Object> = msg_send![&*board, stringForType: &*string(kind)];
                    let value = value?;
                    let length: usize = msg_send![&*value, length];
                    if length == 0 {
                        Some(String::new())
                    } else {
                        utf8_of(&value, text_limit)
                    }
                };
                item.text = text("public.utf8-plain-text");
                item.html = text("public.html");
                let png: Option<Object> = msg_send![&*board, dataForType: &*string("public.png")];
                if let Some(png) = png {
                    item.png = bytes(&png, image_limit);
                } else {
                    let tiff: Option<Object> =
                        msg_send![&*board, dataForType: &*string("public.tiff")];
                    item.tiff = tiff.and_then(|data| bytes(&data, 64 << 20));
                }
            }
            let after: isize = msg_send![&*board, changeCount];
            (before == after).then_some(item)
        })
    }
}

#[cfg(target_os = "macos")]
pub use formats::{copy_formats, pasted_formats};

/// Check the first TIFF directory before asking AppKit to allocate a bitmap.
/// Baseline TIFF stores each dimension inline as one SHORT or LONG.
#[cfg(any(test, target_os = "macos"))]
fn tiff_fits(data: &[u8]) -> bool {
    fn dimensions(data: &[u8]) -> Option<(u32, u32)> {
        let little = match data.get(..4)? {
            b"II*\0" => true,
            b"MM\0*" => false,
            _ => return None,
        };
        let short = |b: &[u8]| -> Option<u16> {
            let b = b.get(..2)?.try_into().ok()?;
            Some(if little {
                u16::from_le_bytes(b)
            } else {
                u16::from_be_bytes(b)
            })
        };
        let long = |b: &[u8]| -> Option<u32> {
            let b = b.get(..4)?.try_into().ok()?;
            Some(if little {
                u32::from_le_bytes(b)
            } else {
                u32::from_be_bytes(b)
            })
        };
        let dir = data.get(long(data.get(4..)?)? as usize..)?;
        let count = usize::from(short(dir)?);
        if count > 1024 {
            return None;
        }
        let mut size = (None, None);
        for field in dir.get(2..2 + 12 * count)?.chunks_exact(12) {
            let slot = match short(field)? {
                256 => &mut size.0,
                257 => &mut size.1,
                _ => continue,
            };
            if slot.is_some() || long(&field[4..])? != 1 {
                return None;
            }
            *slot = Some(match short(&field[2..])? {
                3 => u32::from(short(&field[8..])?),
                4 => long(&field[8..])?,
                _ => return None,
            });
        }
        Some((size.0?, size.1?))
    }
    dimensions(data).is_some_and(|(w, h)| w > 0 && h > 0 && u64::from(w) * u64::from(h) <= 16 << 20)
}

#[test]
fn clipboard_tiff_dimensions_are_bounded() {
    let mut tiff = b"II*\0\x08\0\0\0\x02\0".to_vec();
    for tag in [256u16, 257] {
        tiff.extend(tag.to_le_bytes());
        tiff.extend(4u16.to_le_bytes());
        tiff.extend(1u32.to_le_bytes());
        tiff.extend(4096u32.to_le_bytes());
    }
    assert!(tiff_fits(&tiff));
    assert!(!tiff_fits(&tiff[..30]));
    tiff[33] = 1;
    assert!(!tiff_fits(&tiff));
}
