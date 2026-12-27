//! Waiting for several sockets at once.

use std::io;
use std::os::fd::{AsRawFd, BorrowedFd};
use std::time::Duration;

/// Waits until one of these can be read or is closed, or until the time is over. For each,
/// whether that is so. A signal ends the wait early, with nothing to read.
pub fn wait_readable(files: &[BorrowedFd<'_>], patience: Duration) -> io::Result<Vec<bool>> {
    let mut all: Vec<libc::pollfd> = files.iter().map(|f| libc::pollfd { fd: f.as_raw_fd(), events: libc::POLLIN, revents: 0 }).collect();
    // Rounded up, or the last part of a millisecond would be spent in a circle.
    let millis = patience.as_micros().div_ceil(1000).min(i32::MAX as u128) as libc::c_int;
    // SAFETY: the pointer and the number are those of a list that lives during the call, and the
    // files are borrowed for as long.
    let done = unsafe { libc::poll(all.as_mut_ptr(), all.len() as libc::nfds_t, millis) };
    if done < 0 {
        let error = io::Error::last_os_error();
        return if error.kind() == io::ErrorKind::Interrupted { Ok(vec![false; files.len()]) } else { Err(error) };
    }
    Ok(all.iter().map(|p| p.revents != 0).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::fd::AsFd;
    use std::os::unix::net::UnixStream;

    #[test]
    fn it_says_which_one_has_something() {
        let ((mut a, b), (_c, d)) = (UnixStream::pair().unwrap(), UnixStream::pair().unwrap());
        let look = || wait_readable(&[b.as_fd(), d.as_fd()], Duration::from_millis(10)).unwrap();
        assert_eq!(look(), [false, false]);
        a.write_all(b"x").unwrap();
        assert_eq!(look(), [true, false]);
    }
}
