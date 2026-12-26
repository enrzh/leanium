//! Pictures for the pasteboard of macOS. Text goes there through the tools of the system.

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

/// There is none.
#[cfg(not(target_os = "macos"))]
pub fn copy_png(_: &[u8]) -> bool {
    false
}
