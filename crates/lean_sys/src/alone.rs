//! Starts a program that gets nothing from this one but what it is given.

use std::ffi::OsStr;
use std::io;
use std::os::fd::BorrowedFd;
use std::path::Path;
use std::process::ExitStatus;

/// A program started by [`start_alone`]. Dropping this does nothing to it; who
/// neither waits for it nor asks for its end leaves an entry in the table of
/// processes.
#[derive(Debug)]
pub struct Process(imp::Process);

/// Starts a program with exactly these variables, `input` as its standard input
/// and `errors` for what it prints as errors, else nowhere. It works in `/`.
///
/// No other file is open in it. On macOS some calls can only mark a new
/// descriptor as not to be passed on after they have made it, so one that
/// another thread makes just now would slip into an ordinary child. Here the
/// system closes all that are not named.
///
/// `program` must be a path; it is not searched for.
pub fn start_alone(
    program: &Path,
    args: &[&OsStr],
    variables: &[(&str, &str)],
    input: BorrowedFd<'_>,
    errors: Option<BorrowedFd<'_>>,
) -> io::Result<Process> {
    imp::start(program, args, variables, input, errors).map(Process)
}

impl Process {
    /// Its number. Nobody else has it until its end was asked for or waited for.
    pub fn id(&self) -> u32 {
        self.0.id()
    }

    /// How it has ended, if it has.
    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.0.try_wait()
    }

    /// Waits for its end.
    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        self.0.wait()
    }

    /// Ends it at once. Does nothing if its end is known already.
    pub fn kill(&mut self) -> io::Result<()> {
        self.0.kill()
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::{c_char, c_int, c_short, CStr, CString, OsStr};
    use std::io;
    use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::process::ExitStatusExt;
    use std::path::Path;
    use std::process::ExitStatus;
    use std::ptr::null_mut;

    const NOWHERE: &CStr = c"/dev/null";

    #[derive(Debug)]
    pub struct Process {
        pid: libc::pid_t,
        /// Once this is known the number may belong to another process.
        ended: Option<ExitStatus>,
    }

    fn check(code: c_int) -> io::Result<()> {
        if code == 0 { Ok(()) } else { Err(io::Error::from_raw_os_error(code)) }
    }

    /// A copy above the standard ones, so that putting one in its place cannot
    /// close another that is still needed.
    fn above(fd: BorrowedFd<'_>) -> io::Result<OwnedFd> {
        // SAFETY: `fd` is open. The new one is ours alone.
        unsafe {
            let new = libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 3);
            if new < 0 { Err(io::Error::last_os_error()) } else { Ok(OwnedFd::from_raw_fd(new)) }
        }
    }

    struct Attributes(libc::posix_spawnattr_t);

    impl Attributes {
        fn new() -> io::Result<Attributes> {
            let mut a = null_mut();
            // SAFETY: fills `a`, which is used only if that worked.
            check(unsafe { libc::posix_spawnattr_init(&mut a) })?;
            let mut a = Attributes(a);
            let flags = libc::POSIX_SPAWN_CLOEXEC_DEFAULT | libc::POSIX_SPAWN_SETSIGDEF | libc::POSIX_SPAWN_SETSIGMASK;
            // SAFETY: `a.0` is initialised; the sets are plain data that is
            // filled before it is read, and copied.
            unsafe {
                let mut set: libc::sigset_t = std::mem::zeroed();
                libc::sigemptyset(&mut set);
                check(libc::posix_spawnattr_setsigmask(&mut a.0, &set))?;
                // Rust ignores this one, and a child would go on with that.
                libc::sigaddset(&mut set, libc::SIGPIPE);
                check(libc::posix_spawnattr_setsigdefault(&mut a.0, &set))?;
                check(libc::posix_spawnattr_setflags(&mut a.0, flags as c_short))?;
            }
            Ok(a)
        }
    }

    impl Drop for Attributes {
        fn drop(&mut self) {
            // SAFETY: initialised, and not used afterwards.
            unsafe { libc::posix_spawnattr_destroy(&mut self.0) };
        }
    }

    struct Actions(libc::posix_spawn_file_actions_t);

    impl Actions {
        fn new() -> io::Result<Actions> {
            let mut a = null_mut();
            // SAFETY: fills `a`, which is used only if that worked.
            check(unsafe { libc::posix_spawn_file_actions_init(&mut a) })?;
            Ok(Actions(a))
        }

        /// `to` becomes a copy of this one, or leads nowhere.
        fn put(&mut self, from: Option<&OwnedFd>, to: c_int) -> io::Result<()> {
            // SAFETY: `self.0` is initialised, and the path, which is copied,
            // ends with 0. The numbers are only used when the program starts.
            check(unsafe {
                match from {
                    Some(from) => libc::posix_spawn_file_actions_adddup2(&mut self.0, from.as_raw_fd(), to),
                    None => libc::posix_spawn_file_actions_addopen(&mut self.0, to, NOWHERE.as_ptr(), libc::O_WRONLY, 0),
                }
            })
        }
    }

    impl Drop for Actions {
        fn drop(&mut self) {
            // SAFETY: initialised, and not used afterwards.
            unsafe { libc::posix_spawn_file_actions_destroy(&mut self.0) };
        }
    }

    /// The pointers to these texts, and a null at the end.
    fn list(texts: &[CString]) -> Vec<*mut c_char> {
        texts.iter().map(|t| t.as_ptr().cast_mut()).chain([null_mut()]).collect()
    }

    pub fn start(
        program: &Path,
        args: &[&OsStr],
        variables: &[(&str, &str)],
        input: BorrowedFd<'_>,
        errors: Option<BorrowedFd<'_>>,
    ) -> io::Result<Process> {
        let program = CString::new(program.as_os_str().as_bytes())?;
        let args = args.iter().map(|a| CString::new(a.as_bytes()));
        let args = [Ok(program.clone())].into_iter().chain(args).collect::<Result<Vec<_>, _>>()?;
        let variables = variables.iter().map(|(k, v)| CString::new(format!("{k}={v}"))).collect::<Result<Vec<_>, _>>()?;
        let (input, errors) = (above(input)?, errors.map(above).transpose()?);
        let attributes = Attributes::new()?;
        let mut actions = Actions::new()?;
        actions.put(Some(&input), 0)?;
        actions.put(None, 1)?;
        actions.put(errors.as_ref(), 2)?;
        // SAFETY: as in `put`. (The name without `_np` only exists since macOS 26.)
        check(unsafe { libc::posix_spawn_file_actions_addchdir_np(&mut actions.0, c"/".as_ptr()) })?;
        let (argv, envp) = (list(&args), list(&variables));
        let mut pid = 0;
        // SAFETY: all texts end with 0 and both lists with null; they, the
        // descriptors, `attributes` and `actions` live until the call returns.
        check(unsafe { libc::posix_spawn(&mut pid, program.as_ptr(), &actions.0, &attributes.0, argv.as_ptr(), envp.as_ptr()) })?;
        Ok(Process { pid, ended: None })
    }

    impl Process {
        pub fn id(&self) -> u32 {
            self.pid.unsigned_abs()
        }

        fn look(&mut self, how: c_int) -> io::Result<Option<ExitStatus>> {
            while self.ended.is_none() {
                let mut status = 0;
                // SAFETY: only writes to `status`. The process is a child whose
                // end was not taken yet, so the number is still its own.
                match unsafe { libc::waitpid(self.pid, &mut status, how) } {
                    0 => return Ok(None),
                    -1 => {
                        let error = io::Error::last_os_error();
                        if error.kind() != io::ErrorKind::Interrupted {
                            return Err(error);
                        }
                    }
                    _ => self.ended = Some(ExitStatus::from_raw(status)),
                }
            }
            Ok(self.ended)
        }

        pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
            self.look(libc::WNOHANG)
        }

        pub fn wait(&mut self) -> io::Result<ExitStatus> {
            self.look(0)?.ok_or_else(|| io::ErrorKind::Other.into())
        }

        pub fn kill(&mut self) -> io::Result<()> {
            if self.ended.is_some() {
                return Ok(());
            }
            // SAFETY: the end of this child was not taken yet, so the number
            // cannot belong to another process.
            if unsafe { libc::kill(self.pid, libc::SIGKILL) } == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
        }
    }
}

/// Elsewhere all descriptors can be made in a way that does not pass them on.
#[cfg(not(target_os = "macos"))]
mod imp {
    use std::ffi::OsStr;
    use std::io;
    use std::os::fd::BorrowedFd;
    use std::path::Path;
    use std::process::{Command, Stdio};

    pub type Process = std::process::Child;

    pub fn start(
        program: &Path,
        args: &[&OsStr],
        variables: &[(&str, &str)],
        input: BorrowedFd<'_>,
        errors: Option<BorrowedFd<'_>>,
    ) -> io::Result<Process> {
        let errors = errors.map(|e| e.try_clone_to_owned()).transpose()?;
        Command::new(program)
            .args(args)
            .env_clear()
            .envs(variables.iter().copied())
            .current_dir("/")
            .stdin(input.try_clone_to_owned()?)
            .stdout(Stdio::null())
            .stderr(errors.map_or_else(Stdio::null, Stdio::from))
            .spawn()
    }
}
