//! Pictures, markup and passwords for the pasteboard of macOS. Other text goes there through the tools
//! of the system.

/// Puts a PNG file on the general pasteboard, in place of what is there. For the main thread.
/// False if that has failed, or the program has not loaded AppKit, as one without windows.
#[cfg(target_os = "macos")]
pub fn copy_png(png: &[u8]) -> bool {
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject};

    let (Some(board), Some(data)) = (AnyClass::get(c"NSPasteboard"), AnyClass::get(c"NSData")) else { return false };
    objc2::rc::autoreleasepool(|_| {
        // SAFETY: the methods take and return what is named here; `NSData` copies the bytes of
        // a live slice, and the pasteboard those of the data.
        unsafe {
            let data: Option<Retained<AnyObject>> = msg_send![data, dataWithBytes: png.as_ptr().cast::<std::ffi::c_void>(), length: png.len()];
            let board: Option<Retained<AnyObject>> = msg_send![board, generalPasteboard];
            let (Some(data), Some(board)) = (data, board) else { return false };
            let _: isize = msg_send![&*board, clearContents];
            let kind = crate::mac_app::string("public.png");
            msg_send![&*board, setData: &*data, forType: &*kind]
        }
    })
}

/// Puts text and the markup for it on the general pasteboard, in place of what is there. For the
/// main thread; false as with [`copy_png`].
#[cfg(target_os = "macos")]
pub fn copy_html(text: &str, html: &str) -> bool {
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject};

    let Some(board) = AnyClass::get(c"NSPasteboard") else { return false };
    objc2::rc::autoreleasepool(|_| {
        // SAFETY: the methods take and return what is named here, and the strings live until
        // the pasteboard has copied them.
        unsafe {
            let board: Option<Retained<AnyObject>> = msg_send![board, generalPasteboard];
            let Some(board) = board else { return false };
            let _: isize = msg_send![&*board, clearContents];
            let (html, kind) = (crate::mac_app::string(html), crate::mac_app::string("public.html"));
            let _: bool = msg_send![&*board, setString: &*html, forType: &*kind];
            let (text, kind) = (crate::mac_app::string(text), crate::mac_app::string("public.utf8-plain-text"));
            msg_send![&*board, setString: &*text, forType: &*kind]
        }
    })
}

/// The markup on the general pasteboard, unless it is longer than `most` bytes. For the main
/// thread.
#[cfg(target_os = "macos")]
pub fn pasted_html(most: usize) -> Option<String> {
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject};

    /// `NSUTF8StringEncoding`.
    const UTF8: usize = 4;
    let board = AnyClass::get(c"NSPasteboard")?;
    objc2::rc::autoreleasepool(|_| {
        // SAFETY: the methods take and return what is named here. `UTF8String` is terminated by
        // a zero and lives as long as the pool, which ends after it was copied.
        unsafe {
            let board: Option<Retained<AnyObject>> = msg_send![board, generalPasteboard];
            let kind = crate::mac_app::string("public.html");
            let html: Option<Retained<AnyObject>> = msg_send![&*board?, stringForType: &*kind];
            let html = html?;
            let length: usize = msg_send![&*html, lengthOfBytesUsingEncoding: UTF8];
            if length == 0 || length > most {
                return None;
            }
            let bytes: *const std::ffi::c_char = msg_send![&*html, UTF8String];
            if bytes.is_null() {
                return None;
            }
            Some(std::ffi::CStr::from_ptr(bytes).to_string_lossy().into_owned())
        }
    })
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
