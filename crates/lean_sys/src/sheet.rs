//! Memory that two processes see, for pictures.
//!
//! It has no name that anybody could find: the one that it is made with is gone before this returns, and
//! afterwards there are only two open files, one of which can write. The system lets nobody change its size
//! once that is set (tried on macOS 27.2: `ftruncate` fails the second time), so no one can take
//! memory away from under who reads it.
//!
//! The other process may write at any time. So nobody here gets a slice of it, only copies.

use std::io;
use std::os::fd::OwnedFd;

/// Longest one: a picture of 8192 by 8192.
pub const MAX_SHEET: usize = 256 << 20;
/// Lengths are multiples of this, which is what the graphics processor wants of memory.
pub const SHEET_PAGE: usize = 16 << 10;

/// Memory of another process, or that another process writes to, to be read here.
#[derive(Debug)]
pub struct Sheet {
    memory: imp::Map,
}

impl Sheet {
    /// Makes memory for so many bytes, all of them 0. Returns it with the file for who writes and that for others
    /// who read.
    pub fn new(len: usize) -> io::Result<(Sheet, OwnedFd, OwnedFd)> {
        let len = round(len).ok_or(io::ErrorKind::InvalidInput)?;
        let (writes, reads) = imp::make(len)?;
        Ok((Sheet::open(&reads, len)?, writes, reads))
    }

    /// The memory behind a file that another process has sent, `len` bytes of it.
    pub fn open(file: &OwnedFd, len: usize) -> io::Result<Sheet> {
        let len = round(len).ok_or(io::ErrorKind::InvalidInput)?;
        Ok(Sheet { memory: imp::Map::new(file, len, false)? })
    }

    /// Bytes that it has.
    pub fn len(&self) -> usize {
        self.memory.len
    }

    /// Whether it has none, which is never so.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Copies what is there now, from byte `at` on. False if it does not reach so far.
    pub fn read(&self, at: usize, into: &mut [u8]) -> bool {
        let fits = at.checked_add(into.len()).is_some_and(|end| end <= self.len());
        if fits {
            self.memory.read(at, into);
        }
        fits
    }
}

/// The same memory for who writes, see [`Sheet::new`].
#[derive(Debug)]
pub struct SheetPen {
    memory: imp::Map,
}

impl SheetPen {
    /// The memory behind the file that writes, `len` bytes of it.
    pub fn new(file: &OwnedFd, len: usize) -> io::Result<SheetPen> {
        let len = round(len).ok_or(io::ErrorKind::InvalidInput)?;
        Ok(SheetPen { memory: imp::Map::new(file, len, true)? })
    }

    /// Copies this there, from byte `at` on. False if it does not reach so far.
    pub fn write(&self, at: usize, bytes: &[u8]) -> bool {
        let fits = at.checked_add(bytes.len()).is_some_and(|end| end <= self.memory.len);
        if fits {
            self.memory.write(at, bytes);
        }
        fits
    }
}

/// The length of memory for so many bytes.
fn round(len: usize) -> Option<usize> {
    (1..=MAX_SHEET).contains(&len).then(|| len.next_multiple_of(SHEET_PAGE))
}

#[cfg(target_os = "macos")]
pub(crate) mod imp {
    use std::ffi::{c_void, CString};
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::ptr::{self, NonNull};
    use std::sync::atomic::{AtomicU32, AtomicU8, Ordering};

    /// Memory at an address, given back when this is dropped.
    #[derive(Debug)]
    pub(crate) struct Map {
        pub at: NonNull<c_void>,
        pub len: usize,
        writes: bool,
    }

    // SAFETY: the memory is there for the whole process, and all access here is atomic.
    unsafe impl Send for Map {}
    // SAFETY: as above.
    unsafe impl Sync for Map {}

    impl Map {
        pub fn new(file: &OwnedFd, len: usize, writes: bool) -> io::Result<Map> {
            // SAFETY: plain data for which zeros are valid.
            let mut stat: libc::stat = unsafe { std::mem::zeroed() };
            // SAFETY: the file is open, and the system fills in what is behind the pointer.
            if unsafe { libc::fstat(file.as_raw_fd(), &mut stat) } != 0 {
                return Err(io::Error::last_os_error());
            }
            // Behind its end there would be a signal in place of memory.
            if len == 0 || usize::try_from(stat.st_size).is_ok_and(|size| size < len) || stat.st_size < 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            let may = if writes { libc::PROT_READ | libc::PROT_WRITE } else { libc::PROT_READ };
            // SAFETY: the system chooses a place where nothing is.
            let at = unsafe { libc::mmap(ptr::null_mut(), len, may, libc::MAP_SHARED, file.as_raw_fd(), 0) };
            if at == libc::MAP_FAILED {
                return Err(io::Error::last_os_error());
            }
            Ok(Map { at: NonNull::new(at).ok_or(io::ErrorKind::OutOfMemory)?, len, writes })
        }

        /// Copies from byte `at` on. The caller has seen to it that it is all there.
        pub fn read(&self, at: usize, into: &mut [u8]) {
            assert!(at.checked_add(into.len()).is_some_and(|end| end <= self.len));
            let from = self.at.as_ptr().cast::<u8>().wrapping_add(at);
            // Four bytes at a time if they lie well, which rows of pixels do.
            let words = if from.cast::<u32>().is_aligned() { into.len() / 4 } else { 0 };
            let (four, rest) = into.split_at_mut(words * 4);
            for (i, to) in four.chunks_exact_mut(4).enumerate() {
                // SAFETY: inside of the memory, as was checked, and aligned. What another process writes meanwhile may
                // give any value, but an atomic load has one.
                let word = unsafe { &*from.cast::<AtomicU32>().add(i) }.load(Ordering::Relaxed);
                to.copy_from_slice(&word.to_ne_bytes());
            }
            for (i, to) in rest.iter_mut().enumerate() {
                // SAFETY: as above.
                *to = unsafe { &*from.cast::<AtomicU8>().add(words * 4 + i) }.load(Ordering::Relaxed);
            }
        }

        /// The other way. The caller has seen to it that there is room.
        pub fn write(&self, at: usize, bytes: &[u8]) {
            assert!(self.writes && at.checked_add(bytes.len()).is_some_and(|end| end <= self.len));
            let to = self.at.as_ptr().cast::<u8>().wrapping_add(at);
            let words = if to.cast::<u32>().is_aligned() { bytes.len() / 4 } else { 0 };
            let (four, rest) = bytes.split_at(words * 4);
            for (i, from) in four.as_chunks::<4>().0.iter().enumerate() {
                // SAFETY: inside of memory that can be written, as was checked, and aligned; others only see it
                // through atomic loads.
                unsafe { &*to.cast::<AtomicU32>().add(i) }.store(u32::from_ne_bytes(*from), Ordering::Relaxed);
            }
            for (i, from) in rest.iter().enumerate() {
                // SAFETY: as above.
                unsafe { &*to.cast::<AtomicU8>().add(words * 4 + i) }.store(*from, Ordering::Relaxed);
            }
        }
    }

    impl Drop for Map {
        fn drop(&mut self) {
            // SAFETY: memory that `new` has got, and nobody has a pointer to it any more.
            unsafe { libc::munmap(self.at.as_ptr(), self.len) };
        }
    }

    /// New memory: a file that can write and one that cannot.
    pub fn make(len: usize) -> io::Result<(OwnedFd, OwnedFd)> {
        static NUMBER: AtomicU32 = AtomicU32::new(0);
        let size = libc::off_t::try_from(len).map_err(|_| io::ErrorKind::InvalidInput)?;
        // Somebody may have the name, but then it is not opened.
        for _ in 0..16 {
            let name = CString::new(format!("/leanium-{}-{}", std::process::id(), NUMBER.fetch_add(1, Ordering::Relaxed)))?;
            // SAFETY: a text that ends with 0; the mode is an int, as C passes it.
            let writes = unsafe { libc::shm_open(name.as_ptr(), libc::O_RDWR | libc::O_CREAT | libc::O_EXCL, 0o600 as libc::c_uint) };
            if writes < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::AlreadyExists {
                    continue;
                }
                return Err(error);
            }
            // SAFETY: a new file that nobody else knows of.
            let writes = unsafe { OwnedFd::from_raw_fd(writes) };
            // SAFETY: as above, without a mode, as nothing is made.
            let reads = unsafe { libc::shm_open(name.as_ptr(), libc::O_RDONLY, 0 as libc::c_uint) };
            let error = io::Error::last_os_error();
            // SAFETY: the name that was made above.
            unsafe { libc::shm_unlink(name.as_ptr()) };
            if reads < 0 {
                return Err(error);
            }
            // SAFETY: as above.
            let reads = unsafe { OwnedFd::from_raw_fd(reads) };
            for file in [&writes, &reads] {
                // SAFETY: both are open. Programs that are started do not get them.
                unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
            }
            // SAFETY: the file is open.
            if unsafe { libc::ftruncate(writes.as_raw_fd(), size) } != 0 {
                return Err(io::Error::last_os_error());
            }
            return Ok((writes, reads));
        }
        Err(io::ErrorKind::AlreadyExists.into())
    }
}

/// Only macOS has the graphics processor for which this is.
#[cfg(not(target_os = "macos"))]
pub(crate) mod imp {
    use std::io;
    use std::os::fd::OwnedFd;

    #[derive(Debug)]
    pub(crate) struct Map {
        pub len: usize,
    }

    impl Map {
        pub fn new(_: &OwnedFd, _: usize, _: bool) -> io::Result<Map> {
            Err(io::ErrorKind::Unsupported.into())
        }
        pub fn read(&self, _: usize, _: &mut [u8]) {}
        pub fn write(&self, _: usize, _: &[u8]) {}
    }

    pub fn make(_: usize) -> io::Result<(OwnedFd, OwnedFd)> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn what_one_writes_the_others_read() {
        let (sheet, writes, reads) = Sheet::new(20_000).unwrap();
        assert_eq!(sheet.len(), 2 * SHEET_PAGE);
        let other = Sheet::open(&reads, 20_000).unwrap();
        let mut got = [9; 7];
        assert!(other.read(4, &mut got) && got == [0; 7]);
        let map = imp::Map::new(&writes, 2 * SHEET_PAGE, true).unwrap();
        for i in 0..64u8 {
            // SAFETY: memory of this test that can be written, and nobody reads now.
            unsafe { map.at.as_ptr().cast::<u8>().add(usize::from(i)).write(i) };
        }
        for (at, len) in [(0, 64), (4, 7), (5, 11), (63, 1)] {
            let mut got = vec![0; len];
            assert!(sheet.read(at, &mut got) && other.read(at, &mut got));
            assert_eq!(got, (at as u8..(at + len) as u8).collect::<Vec<_>>());
        }
        assert!(sheet.read(sheet.len(), &mut []) && !sheet.read(sheet.len() - 3, &mut [0; 4]) && !sheet.read(usize::MAX, &mut [0; 2]));
    }

    #[test]
    fn a_pen_writes_what_is_read_and_not_beyond() {
        let (sheet, writes, reads) = Sheet::new(100).unwrap();
        let pen = SheetPen::new(&writes, 100).unwrap();
        assert!(SheetPen::new(&reads, 100).is_err());
        for (at, bytes) in [(0, &b"abcdefg"[..]), (9, b"hijkl"), (SHEET_PAGE - 2, b"mn")] {
            let mut got = vec![0; bytes.len()];
            assert!(pen.write(at, bytes) && sheet.read(at, &mut got));
            assert_eq!(got, bytes);
        }
        assert!(!pen.write(SHEET_PAGE - 1, b"xy") && !pen.write(usize::MAX, b"x"));
    }

    #[test]
    fn who_reads_cannot_write_and_nobody_can_shrink_it() {
        let (_sheet, writes, reads) = Sheet::new(1).unwrap();
        assert!(imp::Map::new(&reads, SHEET_PAGE, true).is_err());
        for file in [&writes, &reads] {
            use std::os::fd::AsRawFd;
            // SAFETY: the file is open.
            assert_ne!(unsafe { libc::ftruncate(file.as_raw_fd(), 0) }, 0);
        }
        // It is not longer than it says.
        assert!(Sheet::open(&reads, SHEET_PAGE + 1).is_err());
        assert!(Sheet::new(0).is_err() && Sheet::new(MAX_SHEET + 1).is_err());
        // Something else that is open is none.
        let null: OwnedFd = std::fs::File::open("/dev/null").unwrap().into();
        assert!(Sheet::open(&null, 1).is_err());
    }
}
