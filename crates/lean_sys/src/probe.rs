//! What `lean_js/examples/fence.rs` needs to find out how a process can be
//! fenced in. Only with the feature `probe`, which nothing else uses: none of
//! this is a decision yet.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::io;
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::ptr::{null, null_mut};
use std::sync::OnceLock;

use block2::{Block, RcBlock};

type Object = *mut c_void;

// <sandbox.h>
extern "C" {
    fn sandbox_init(profile: *const c_char, flags: u64, error: *mut *mut c_char) -> c_int;
    fn sandbox_free_error(error: *mut c_char);
}

// <xpc/xpc.h>, <xpc/connection.h>; all of it in libSystem.
extern "C" {
    static _xpc_type_dictionary: [u8; 0];
    fn xpc_main(handler: extern "C" fn(Object)) -> !;
    fn xpc_transaction_begin();
    fn xpc_get_type(object: Object) -> *const c_void;
    fn xpc_release(object: Object);
    fn xpc_connection_create(name: *const c_char, queue: *mut c_void) -> Object;
    fn xpc_connection_set_event_handler(connection: Object, handler: *mut c_void);
    fn xpc_connection_resume(connection: Object);
    fn xpc_connection_cancel(connection: Object);
    fn xpc_connection_send_message(connection: Object, message: Object);
    fn xpc_connection_send_message_with_reply_sync(connection: Object, message: Object) -> Object;
    fn xpc_dictionary_create(keys: *const *const c_char, values: *const Object, count: usize) -> Object;
    fn xpc_dictionary_create_reply(original: Object) -> Object;
    fn xpc_dictionary_set_fd(dictionary: Object, key: *const c_char, fd: c_int);
    fn xpc_dictionary_dup_fd(dictionary: Object, key: *const c_char) -> c_int;
    fn xpc_dictionary_set_int64(dictionary: Object, key: *const c_char, value: i64);
    fn xpc_dictionary_get_int64(dictionary: Object, key: *const c_char) -> i64;
}

const SOCKET: &CStr = c"socket";
const PID: &CStr = c"pid";

/// Fences this process in for good, with a profile in the language of the
/// system's own ones.
///
/// Deprecated, and more than that: the header only knows profiles by name, and
/// calls all other flags reserved. Whether a profile of our own still works is
/// what the probe is to find out.
pub fn confine(profile: &str) -> io::Result<()> {
    let profile = CString::new(profile)?;
    let mut error = null_mut();
    // SAFETY: both pointers are valid during the call. It only changes what the
    // system lets this process do.
    if unsafe { sandbox_init(profile.as_ptr(), 0, &mut error) } == 0 {
        return Ok(());
    }
    if error.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: after a failure it is a text that ends with 0 and is ours until it
    // is given back, once.
    let text = unsafe {
        let text = CStr::from_ptr(error).to_string_lossy().into_owned();
        sandbox_free_error(error);
        text
    };
    Err(io::Error::other(text))
}

/// Whether this process could send signals to another one. None is sent.
pub fn can_signal(pid: i32) -> bool {
    // SAFETY: signal 0 only looks whether another one would be allowed.
    pid > 0 && unsafe { libc::kill(pid, 0) } == 0
}

static HANDLER: OnceLock<fn(OwnedFd)> = OnceLock::new();

/// Makes this process an XPC service, for a program in an `.xpc` bundle. Each
/// message of [`Service::start`] calls `handler` on a thread of its own.
pub fn serve(handler: fn(OwnedFd)) -> ! {
    let _ = HANDLER.set(handler);
    // SAFETY: the function has the type that is asked for. This never returns.
    unsafe { xpc_main(accept) }
}

extern "C" fn accept(connection: Object) {
    let block = RcBlock::new(move |event: Object| {
        // SAFETY: XPC calls this with an object that lives during the call, and
        // while the connection lives. The type is looked at before it is used
        // as a dictionary. `dup_fd` returns a new descriptor, or -1. The reply
        // is null or ours, and released once.
        let socket = unsafe {
            if xpc_get_type(event) != (&raw const _xpc_type_dictionary).cast() {
                return;
            }
            // Without it the system ends the service when it looks idle.
            xpc_transaction_begin();
            let reply = xpc_dictionary_create_reply(event);
            if !reply.is_null() {
                xpc_dictionary_set_int64(reply, PID.as_ptr(), std::process::id().into());
                xpc_connection_send_message(connection, reply);
                xpc_release(reply);
            }
            let fd = xpc_dictionary_dup_fd(event, SOCKET.as_ptr());
            (fd >= 0).then(|| OwnedFd::from_raw_fd(fd))
        };
        if let (Some(socket), Some(handler)) = (socket, HANDLER.get()) {
            std::thread::spawn(move || handler(socket));
        }
    });
    // SAFETY: `connection` is a new one that waits for a handler. It copies the
    // block, which has the type that is asked for.
    unsafe {
        set_handler(connection, &block);
        xpc_connection_resume(connection);
    }
}

/// # Safety
///
/// `connection` must be a connection that has no handler yet.
unsafe fn set_handler(connection: Object, block: &RcBlock<dyn Fn(Object)>) {
    let block: *mut Block<dyn Fn(Object)> = RcBlock::as_ptr(block);
    // SAFETY: as the caller promises; the block lives during the call.
    unsafe { xpc_connection_set_event_handler(connection, block.cast()) };
}

/// A connection to an XPC service of this program's bundle.
pub struct Service {
    connection: Object,
    /// The process that has answered.
    pub pid: i64,
}

impl Service {
    /// Starts the service if it does not run, and hands it a socket.
    pub fn start(name: &str, socket: BorrowedFd<'_>) -> io::Result<Service> {
        let name = CString::new(name)?;
        let block = RcBlock::new(|_: Object| {});
        // SAFETY: `name` ends with 0 and is copied; no queue means the usual
        // one. The new connection is ours; it gets its handler and is started
        // once. The message is ours as well and released once, as is the reply,
        // whose type is looked at before it is used as a dictionary. The socket
        // is duplicated.
        unsafe {
            let connection = xpc_connection_create(name.as_ptr(), null_mut());
            if connection.is_null() {
                return Err(io::Error::other("no connection"));
            }
            set_handler(connection, &block);
            xpc_connection_resume(connection);
            let message = xpc_dictionary_create(null(), null(), 0);
            xpc_dictionary_set_fd(message, SOCKET.as_ptr(), socket.as_raw_fd());
            let reply = xpc_connection_send_message_with_reply_sync(connection, message);
            xpc_release(message);
            let answered = xpc_get_type(reply) == (&raw const _xpc_type_dictionary).cast();
            let pid = if answered { xpc_dictionary_get_int64(reply, PID.as_ptr()) } else { 0 };
            xpc_release(reply);
            let service = Service { connection, pid };
            if answered { Ok(service) } else { Err(io::Error::other("the service does not answer")) }
        }
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        // SAFETY: it is ours, and nobody uses it afterwards.
        unsafe {
            xpc_connection_cancel(self.connection);
            xpc_release(self.connection);
        }
    }
}
