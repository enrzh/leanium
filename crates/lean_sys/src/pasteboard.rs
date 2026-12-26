//! Pictures and passwords for the pasteboard of macOS. Other text goes there through the tools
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
