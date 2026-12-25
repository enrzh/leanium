//! The process at the other end.
//!
//! It is a program of its own, not a copy of this one, and gets the socket as
//! its standard input. So nothing has to be passed on by number, and it can
//! close everything else that it may have inherited.

use std::ffi::OsStr;
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

/// Time between two looks whether it has ended.
const LOOK: Duration = Duration::from_millis(5);

/// A helper that runs. Dropping it kills the process: what is taken over does
/// not end because it is asked to.
///
/// If the browser itself is killed, nobody does that. A helper ends when its
/// socket is closed, but one that was taken over need not.
#[derive(Debug)]
pub struct Helper(Child);

impl Helper {
    /// Starts a program with a new pair of sockets and returns this end. It
    /// gets no variables but those for the allocator, which it would otherwise
    /// have to start itself again for, and `errors` as the place for what it
    /// prints.
    pub fn start<S: AsRef<OsStr>>(program: &Path, args: &[S], errors: Stdio) -> io::Result<(Helper, UnixStream)> {
        let (ours, theirs) = UnixStream::pair()?;
        // The command holds the other end until it is dropped; as long as there
        // is a copy here nobody would hear that the process is gone.
        let child = Command::new(program)
            .args(args)
            .env_clear()
            .envs(lean_sys::ALLOCATOR_ENV.iter().copied())
            .current_dir("/")
            .stdin(OwnedFd::from(theirs))
            .stdout(Stdio::null())
            .stderr(errors)
            .spawn()?;
        Ok((Helper(child), ours))
    }

    /// Number of the process, valid as long as this exists.
    pub fn id(&self) -> u32 {
        self.0.id()
    }

    /// How it has ended, if it has.
    pub fn ended(&mut self) -> io::Result<Option<ExitStatus>> {
        self.0.try_wait()
    }

    /// Waits for its end, and kills it when it takes too long. Ask it to stop or
    /// close the connection before; not for the thread of the window.
    pub fn end(mut self, patience: Duration) -> io::Result<ExitStatus> {
        let start = Instant::now();
        while start.elapsed() < patience {
            if let Some(status) = self.0.try_wait()? {
                return Ok(status);
            }
            std::thread::sleep(LOOK);
        }
        self.0.kill()?;
        self.0.wait()
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        // Neither does anything if it has ended.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The socket to the browser, for the start of `main` in a helper, before it
/// has opened anything: everything else that is open is closed.
pub fn inherited() -> io::Result<UnixStream> {
    lean_sys::close_inherited();
    let socket = UnixStream::from(io::stdin().as_fd().try_clone_to_owned()?);
    // An error if it is something else, as when a user starts the program.
    socket.local_addr()?;
    Ok(socket)
}
