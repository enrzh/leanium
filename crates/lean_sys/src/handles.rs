//! Bytes and open files through a Unix socket.
//!
//! The rest of a connection between processes is `lean_ipc`; only this needs
//! `unsafe`, as the standard library cannot send descriptors.

use std::io;
use std::mem::size_of;
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd};

use libc::c_int;

/// Most descriptors that [`send_with_handles`] takes at once.
pub const MAX_HANDLES: usize = 16;
/// How many can arrive at once. It is more than anybody here sends, so that
/// those of a sender who does not keep to that are closed rather than cut off,
/// in which case the system may keep them open in this process.
const ROOM: usize = 256;
/// Memory for their message, aligned for its head.
type Control = [u64; ROOM / 2 + 8];

#[cfg(any(target_os = "linux", target_os = "android"))]
const RECEIVE: c_int = libc::MSG_CMSG_CLOEXEC;
#[cfg(not(any(target_os = "linux", target_os = "android")))]
const RECEIVE: c_int = 0;

/// Lets this many bytes wait in a socket in each direction, instead of the 8 KB
/// of macOS: each time it is full, the system changes between two processes. It
/// is only faster, so it does not matter if the system refuses.
pub fn widen_socket(socket: BorrowedFd<'_>, bytes: usize) {
    let size = c_int::try_from(bytes).unwrap_or(c_int::MAX);
    for option in [libc::SO_SNDBUF, libc::SO_RCVBUF] {
        // SAFETY: the option is an int, which is what the pointer and the size
        // say; the system only reads it.
        unsafe {
            libc::setsockopt(
                socket.as_raw_fd(),
                libc::SOL_SOCKET,
                option,
                (&raw const size).cast(),
                size_of::<c_int>() as libc::socklen_t,
            );
        }
    }
}

/// Sends some of `bytes`, and all of `handles` with the first of them. Returns
/// how many bytes were taken; the others have to follow without the handles.
///
/// If the other end is gone that is an error, never a signal.
pub fn send_with_handles(socket: BorrowedFd<'_>, bytes: &[u8], handles: &[OwnedFd]) -> io::Result<usize> {
    // Without a byte to travel with, handles would be lost.
    if handles.len() > MAX_HANDLES || (bytes.is_empty() && !handles.is_empty()) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut control: Control = [0; ROOM / 2 + 8];
    let mut part = libc::iovec { iov_base: bytes.as_ptr().cast_mut().cast(), iov_len: bytes.len() };
    // SAFETY: `msghdr` is plain data for which zeros are valid.
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &raw mut part;
    message.msg_iovlen = 1;
    if !handles.is_empty() {
        let size = (handles.len() * size_of::<c_int>()) as libc::c_uint;
        // SAFETY: `control` is aligned for a `cmsghdr`, and has room for one
        // with `MAX_HANDLES` descriptors, which was checked above. So the first
        // header and the data behind it are inside of it.
        unsafe {
            message.msg_control = control.as_mut_ptr().cast();
            message.msg_controllen = libc::CMSG_SPACE(size) as _;
            let head = libc::CMSG_FIRSTHDR(&message);
            (*head).cmsg_level = libc::SOL_SOCKET;
            (*head).cmsg_type = libc::SCM_RIGHTS;
            (*head).cmsg_len = libc::CMSG_LEN(size) as _;
            let data = libc::CMSG_DATA(head).cast::<c_int>();
            for (i, handle) in handles.iter().enumerate() {
                data.add(i).write_unaligned(handle.as_raw_fd());
            }
        }
    }
    loop {
        // SAFETY: `message` points to `part`, `bytes` and `control`, which all
        // live until the call returns; the system only reads them.
        let sent = unsafe { libc::sendmsg(socket.as_raw_fd(), &message, libc::MSG_NOSIGNAL) };
        if let Ok(sent) = usize::try_from(sent) {
            return Ok(sent);
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

/// Reads what is there into `into`, and adds the descriptors that came with it
/// to `handles`. Waits if there is nothing. 0 bytes mean that the other end is
/// closed.
///
/// Programs started later do not inherit the descriptors. (On macOS one that is
/// started by another thread at the same moment can.) What they are is up to
/// the sender: look before use.
///
/// # Errors
///
/// Those of `recvmsg`; and `InvalidData` if there were more descriptors than
/// anybody may send. They are closed then.
pub fn receive_with_handles(socket: BorrowedFd<'_>, into: &mut [u8], handles: &mut Vec<OwnedFd>) -> io::Result<usize> {
    let mut control: Control = [0; ROOM / 2 + 8];
    let mut part = libc::iovec { iov_base: into.as_mut_ptr().cast(), iov_len: into.len() };
    // SAFETY: `msghdr` is plain data for which zeros are valid.
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &raw mut part;
    message.msg_iovlen = 1;
    let received = loop {
        message.msg_control = control.as_mut_ptr().cast();
        message.msg_controllen = size_of::<Control>() as _;
        // SAFETY: `message` points to `part`, `into` and `control`, which are
        // writable, have the sizes that it says and live until the call returns.
        let received = unsafe { libc::recvmsg(socket.as_raw_fd(), &mut message, RECEIVE) };
        if let Ok(received) = usize::try_from(received) {
            break received;
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    };
    let mut arrived = Vec::new();
    let end = control.as_ptr() as usize + (message.msg_controllen as usize).min(size_of::<Control>());
    // SAFETY: the system has filled `control` with headers up to
    // `msg_controllen`, and the macros go from one to the next inside of that.
    // The length of the last one may be that before it was cut off, so it is
    // held to the end as well. Each number is a descriptor that the system has
    // just opened for this process, and nobody else knows of it.
    unsafe {
        let mut head = libc::CMSG_FIRSTHDR(&message);
        while !head.is_null() {
            if (*head).cmsg_level == libc::SOL_SOCKET && (*head).cmsg_type == libc::SCM_RIGHTS {
                let data = libc::CMSG_DATA(head);
                let said = ((*head).cmsg_len as usize).saturating_sub(libc::CMSG_LEN(0) as usize);
                let size = said.min(end.saturating_sub(data as usize));
                for i in 0..size / size_of::<c_int>() {
                    let fd = data.cast::<c_int>().add(i).read_unaligned();
                    if fd >= 0 {
                        if RECEIVE == 0 {
                            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
                        }
                        arrived.push(OwnedFd::from_raw_fd(fd));
                    }
                }
            }
            head = libc::CMSG_NXTHDR(&message, head);
        }
    }
    if message.msg_flags & libc::MSG_CTRUNC != 0 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    handles.append(&mut arrived);
    Ok(received)
}
