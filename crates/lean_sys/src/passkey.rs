//! Main-thread AuthenticationServices bridge. The delegate never calls Rust.
use objc2::{rc::autoreleasepool, MainThreadMarker};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::ffi::c_void;
use std::ptr::NonNull;

#[repr(C)]
struct Bytes {
    ptr: *const u8,
    len: usize,
}

fn bytes(v: &[u8]) -> Bytes {
    Bytes {
        ptr: v.as_ptr(),
        len: v.len(),
    }
}

unsafe extern "C" {
    fn lean_passkey_state() -> i32;
    fn lean_passkey_new(view: *mut c_void) -> *mut c_void;
    fn lean_passkey_start(
        handle: *mut c_void,
        origin: Bytes,
        rp: Bytes,
        challenge: Bytes,
        name: Bytes,
        display: Bytes,
        user: Bytes,
        ids: *const Bytes,
        count: usize,
        uv: i32,
        hybrid: i32,
    );
    fn lean_passkey_poll(handle: *mut c_void) -> i32;
    fn lean_passkey_field(handle: *mut c_void, index: usize) -> Bytes;
    fn lean_passkey_drop(handle: *mut c_void);
}

/// Browser permission status. Reading it never requests access.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// Unsupported, unentitled or denied.
    None,
    /// Only offer an explicit opt-in.
    Ask,
    /// Browser authorized. The OS may also confirm device configuration.
    Allowed {
        /// Confirmed by the system on macOS 26.2 and later.
        configured: bool,
    },
}

/// Query the running browser, without enumerating credentials.
pub fn access() -> Access {
    if MainThreadMarker::new().is_none() {
        return Access::None;
    }
    // SAFETY: main thread, no borrowed arguments.
    match autoreleasepool(|_| unsafe { lean_passkey_state() }) {
        1 => Access::Ask,
        n @ 2..=3 => Access::Allowed { configured: n == 3 },
        _ => Access::None,
    }
}

/// A retained delegate, confined to its creating main thread.
pub struct Ceremony(NonNull<c_void>);

/// Native response fields, still subject to browser validation.
pub struct Reply {
    /// Exact signed client data.
    pub client: Vec<u8>,
    /// Credential identifier.
    pub id: Vec<u8>,
    /// Attestation object for registration, authenticator data for assertion.
    pub data: Vec<u8>,
    /// Assertion signature.
    pub signature: Vec<u8>,
    /// Assertion user handle, empty if absent.
    pub user: Vec<u8>,
    /// System reported a cross-platform credential.
    pub remote: bool,
}

/// Progress of the single selected ceremony.
pub enum Progress {
    /// Authorization granted, recheck window before presenting.
    Ready,
    /// Waiting for system UI.
    Pending,
    /// Cancelled or failed.
    Failed,
    /// System returned a credential.
    Done(Reply),
}

impl Ceremony {
    /// Begin after explicit consent, requesting browser access if necessary.
    pub fn new(window: &impl HasWindowHandle) -> Option<Self> {
        MainThreadMarker::new()?;
        let RawWindowHandle::AppKit(handle) = window.window_handle().ok()?.as_raw() else {
            return None;
        };
        // SAFETY: borrowed live AppKit view. A non-null result transfers one retain.
        autoreleasepool(|_| unsafe {
            NonNull::new(lean_passkey_new(handle.ns_view.as_ptr())).map(Self)
        })
    }

    /// Present once. Empty user ID denotes an assertion.
    pub fn start(
        &mut self,
        origin: &str,
        rp: &str,
        challenge: &[u8],
        name: &str,
        display: &str,
        user: &[u8],
        ids: &[Vec<u8>],
        uv: &str,
        hybrid: bool,
    ) {
        let ids: Vec<_> = ids.iter().map(|id| bytes(id)).collect();
        let uv = match uv {
            "required" => 1,
            "discouraged" => 2,
            _ => 0,
        };
        // SAFETY: all buffers live through this synchronous copy, on the main thread.
        autoreleasepool(|_| unsafe {
            if lean_passkey_poll(self.0.as_ptr()) == 1 {
                lean_passkey_start(
                    self.0.as_ptr(),
                    bytes(origin.as_bytes()),
                    bytes(rp.as_bytes()),
                    bytes(challenge),
                    bytes(name.as_bytes()),
                    bytes(display.as_bytes()),
                    bytes(user),
                    ids.as_ptr(),
                    ids.len(),
                    uv,
                    hybrid.into(),
                );
            }
        });
    }

    fn field(&self, index: usize, limit: usize) -> Option<Vec<u8>> {
        // SAFETY: immutable NSData retained by the delegate until drop, copied immediately.
        let b = unsafe { lean_passkey_field(self.0.as_ptr(), index) };
        if b.len == 0 {
            return Some(Vec::new());
        }
        if b.ptr.is_null() || b.len > limit {
            return None;
        }
        // SAFETY: the retained buffer has the checked length above.
        Some(unsafe { std::slice::from_raw_parts(b.ptr, b.len) }.to_vec())
    }

    /// Copy bounded results while the delegate is alive.
    pub fn poll(&self) -> Progress {
        // SAFETY: this handle is owned until Drop.
        match unsafe { lean_passkey_poll(self.0.as_ptr()) } {
            0 => Progress::Pending,
            1 => Progress::Ready,
            n @ 2..=3 => {
                let read = || {
                    Some(Reply {
                        client: self.field(0, 8192)?,
                        id: self.field(1, 1023)?,
                        data: self.field(2, 7609)?,
                        signature: self.field(3, 1024)?,
                        user: self.field(4, 64)?,
                        remote: n == 3,
                    })
                };
                read().map_or(Progress::Failed, Progress::Done)
            }
            _ => Progress::Failed,
        }
    }
}

impl Drop for Ceremony {
    fn drop(&mut self) {
        // SAFETY: balance the sole ownership transfer from lean_passkey_new.
        unsafe { lean_passkey_drop(self.0.as_ptr()) }
    }
}
