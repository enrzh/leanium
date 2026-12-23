//! Growable arrays that own whole pages.
//!
//! The system allocators keep what is freed to them: after a document of
//! 100k elements is dropped, macOS' malloc gives none of its 12 MB back, and
//! the next document adds to it. [`PageVec`] and [`PageString`] therefore take
//! their memory from the OS directly once they are larger than
//! [`HEAP_LIMIT`], and unmap it when they are dropped.
//!
//! A mapping reserves far more address space than it needs now. Pages that
//! were never written cost nothing, so there is no slack to pay for, and
//! growth neither copies (except when a reservation is used up, at every 16th
//! doubling of the size) nor holds two copies.

use std::alloc::Layout;
use std::fmt;
use std::ops::{Deref, DerefMut, Range};
use std::ptr::NonNull;
use std::sync::atomic::AtomicU32;

/// Arrays up to this many bytes live on the ordinary heap, so that small
/// documents do not pay for page rounding and system calls.
pub const HEAP_LIMIT: usize = 32 * 1024;
/// A new mapping reserves this many times the bytes that are needed.
const RESERVE_FACTOR: usize = 16;
/// Bytes moved at a time when a mapping is replaced; bounds the extra memory.
const MOVE_STEP: usize = 1 << 20;

/// The page size of this system.
pub fn page_size() -> usize {
    #[cfg(unix)]
    {
        static SIZE: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
        *SIZE.get_or_init(|| {
            // SAFETY: `sysconf` with a valid name has no preconditions.
            let n = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
            usize::try_from(n)
                .ok()
                .filter(|n| n.is_power_of_two())
                .unwrap_or(16 * 1024)
        })
    }
    #[cfg(not(unix))]
    {
        4096
    }
}

fn round_up(bytes: usize) -> Option<usize> {
    bytes.checked_next_multiple_of(page_size())
}

/// Maps `bytes` (a multiple of the page size) of zeroed memory.
#[cfg(unix)]
fn map(bytes: usize) -> Option<NonNull<u8>> {
    // SAFETY: an anonymous private mapping at an address the kernel picks; it
    // does not touch existing memory. The result is checked below.
    let p = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            bytes,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_NORESERVE,
            -1,
            0,
        )
    };
    if p == libc::MAP_FAILED {
        return None;
    }
    NonNull::new(p.cast())
}

#[cfg(not(unix))]
fn map(_bytes: usize) -> Option<NonNull<u8>> {
    None
}

/// Unmaps whole pages.
///
/// # Safety
/// `at..at + bytes` must be page-aligned, lie in one mapping made by [`map`],
/// and not be used afterwards.
#[cfg(unix)]
unsafe fn unmap(at: *mut u8, bytes: usize) {
    if bytes != 0 {
        // SAFETY: guaranteed by the caller. A failure would leak the range.
        let rc = unsafe { libc::munmap(at.cast(), bytes) };
        debug_assert_eq!(rc, 0);
    }
}

#[cfg(not(unix))]
unsafe fn unmap(_at: *mut u8, _bytes: usize) {}

/// Replaces whole pages of a mapping by fresh ones that cost nothing until
/// they are written. Returns whether that worked.
///
/// # Safety
/// `at..at + bytes` must be page-aligned, lie in one mapping made by [`map`],
/// and hold nothing that is still needed.
#[cfg(target_os = "linux")]
unsafe fn renew(at: *mut u8, bytes: usize) -> bool {
    // Not `mmap` with MAP_FIXED: when that fails, Linux may have removed the
    // old pages already, and the array would have a hole.
    // SAFETY: guaranteed by the caller. On private anonymous memory this drops
    // the pages; the mapping stays and reads as zeros.
    unsafe { libc::madvise(at.cast(), bytes, libc::MADV_DONTNEED) == 0 }
}

/// See above.
///
/// # Safety
/// As above.
#[cfg(all(unix, not(target_os = "linux")))]
unsafe fn renew(at: *mut u8, bytes: usize) -> bool {
    // MADV_DONTNEED keeps the contents and the footprint on macOS.
    // SAFETY: guaranteed by the caller; MAP_FIXED replaces only pages that the
    // caller owns. If it fails, macOS puts the old pages back.
    let p = unsafe {
        libc::mmap(
            at.cast(),
            bytes,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_NORESERVE | libc::MAP_FIXED,
            -1,
            0,
        )
    };
    p != libc::MAP_FAILED
}

#[cfg(not(unix))]
unsafe fn renew(_at: *mut u8, _bytes: usize) -> bool {
    false
}

/// Makes the bytes at `at` ordinary initialised memory without changing them.
///
/// The padding of records is not initialised as far as the compiler knows, and
/// reading it as `u8` would be undefined. Assembly works on the machine's
/// memory, where every byte has a value: this block stands for one that reads
/// each byte and writes the same value back. Being opaque, it may also be the
/// place where the provenance of pointers in the records is exposed (before
/// packing) and picked up again (after unpacking).
fn settle(at: *mut u8, bytes: usize) {
    #[cfg(not(miri))]
    // SAFETY: the block has no instructions, so it cannot break anything; the
    // options say only that it leaves the stack and the flags alone.
    unsafe {
        std::arch::asm!("/* {0} {1} */", in(reg) at, in(reg) bytes, options(nostack, preserves_flags));
    }
    // Miri has no assembly; its tests use records without padding.
    #[cfg(miri)]
    let _ = (at, bytes);
}

/// A `Vec` for plain data that owns whole pages once it is larger than
/// [`HEAP_LIMIT`]. See the [module documentation](self).
///
/// Dereferences to a contiguous slice, so reads cost the same as with a `Vec`.
/// Dropping it returns the memory to the OS at once, and
/// [`shrink_to_fit`](Self::shrink_to_fit) returns the pages past the end
/// while keeping the address range, so that later appends do not copy.
///
/// Like `Vec`, it aborts when the system is out of memory.
pub struct PageVec<T: Copy> {
    ptr: NonNull<T>,
    len: usize,
    /// Elements that fit without growing.
    cap: usize,
    /// Bytes of the mapping; 0 while the array is on the heap.
    mapped: usize,
    /// Elements that may have been written since the pages were fresh.
    /// At least `len` as of the last `grow`, `truncate` or `shrink_to_fit`.
    high: usize,
}

// SAFETY: the array owns its memory exclusively, like `Vec<T>`.
unsafe impl<T: Copy + Send> Send for PageVec<T> {}
// SAFETY: shared access only hands out `&T`, like `Vec<T>`.
unsafe impl<T: Copy + Sync> Sync for PageVec<T> {}

impl<T: Copy> PageVec<T> {
    const SIZE: usize = {
        assert!(size_of::<T>() != 0, "PageVec needs a type with a size");
        assert!(align_of::<T>() <= 4096);
        size_of::<T>()
    };

    /// An empty array. Allocates nothing.
    pub const fn new() -> Self {
        PageVec {
            ptr: NonNull::dangling(),
            len: 0,
            cap: 0,
            mapped: 0,
            high: 0,
        }
    }

    /// An empty array with room for `n` elements.
    pub fn with_capacity(n: usize) -> Self {
        let mut v = Self::new();
        if n > 0 {
            v.set_capacity(n);
        }
        v
    }

    /// Elements that fit without growing. For large arrays this is reserved
    /// address space, not memory; see [`bytes`](Self::bytes).
    pub fn capacity(&self) -> usize {
        self.cap
    }

    /// Bytes of memory held: the heap block, or the pages written so far.
    pub fn bytes(&self) -> usize {
        if self.mapped == 0 {
            self.cap * Self::SIZE
        } else {
            let used = self.high.max(self.len) * Self::SIZE;
            round_up(used).unwrap_or(used).min(self.mapped)
        }
    }

    /// Whether the array owns pages rather than a heap block.
    pub fn is_mapped(&self) -> bool {
        self.mapped != 0
    }

    /// Appends an element.
    #[inline]
    pub fn push(&mut self, value: T) {
        if self.len == self.cap {
            self.grow(1);
        }
        // SAFETY: `len < cap` now, so the slot is inside the allocation, which
        // is aligned for `T` and not borrowed (`&mut self`).
        unsafe { self.ptr.as_ptr().add(self.len).write(value) };
        self.len += 1;
    }

    /// Removes and returns the last element.
    pub fn pop(&mut self) -> Option<T> {
        let last = *self.last()?;
        self.truncate(self.len - 1);
        Some(last)
    }

    /// Makes room for `need` more elements.
    #[inline]
    pub fn reserve(&mut self, need: usize) {
        if self.cap - self.len < need {
            self.grow(need);
        }
    }

    /// Appends a copy of `items`.
    #[inline]
    pub fn extend_from_slice(&mut self, items: &[T]) {
        self.reserve(items.len());
        // SAFETY: `reserve` made room for `items.len()` elements after `len`.
        // `items` cannot overlap them: it is borrowed while `self` is
        // borrowed mutably.
        unsafe {
            let end = self.ptr.as_ptr().add(self.len);
            std::ptr::copy_nonoverlapping(items.as_ptr(), end, items.len());
        }
        self.len += items.len();
    }

    /// Appends a copy of `range` of this array. Panics if it is out of bounds.
    pub fn extend_from_within(&mut self, range: Range<usize>) {
        assert!(range.start <= range.end && range.end <= self.len);
        let n = range.end - range.start;
        self.reserve(n);
        // SAFETY: the source is inside the first `len` elements (checked
        // above), the target is the reserved room after them, so both are
        // valid and do not overlap.
        unsafe {
            let p = self.ptr.as_ptr();
            std::ptr::copy_nonoverlapping(p.add(range.start), p.add(self.len), n);
        }
        self.len += n;
    }

    /// Sets the length to `len`, filling new slots with `value`.
    pub fn resize(&mut self, len: usize, value: T) {
        if len <= self.len {
            self.truncate(len);
            return;
        }
        self.reserve(len - self.len);
        for i in self.len..len {
            // SAFETY: `i < len <= cap` after `reserve`.
            unsafe { self.ptr.as_ptr().add(i).write(value) };
        }
        self.len = len;
    }

    /// Drops the elements from `len` on. Keeps the memory.
    #[inline]
    pub fn truncate(&mut self, len: usize) {
        if len < self.len {
            self.high = self.high.max(self.len);
            self.len = len;
        }
    }

    /// Empties the array. Keeps the memory.
    pub fn clear(&mut self) {
        self.truncate(0);
    }

    /// Inserts an element at `at` and moves those after it. Panics if `at` is
    /// past the end.
    pub fn insert(&mut self, at: usize, value: T) {
        assert!(at <= self.len);
        self.push(value);
        self[at..].rotate_right(1);
    }

    /// Removes and returns the element at `at` and moves those after it.
    /// Panics if `at` is out of bounds.
    pub fn remove(&mut self, at: usize) -> T {
        let gone = self[at];
        self.copy_within(at + 1.., at);
        self.truncate(self.len - 1);
        gone
    }

    /// Keeps the elements for which `keep` returns true, in order.
    pub fn retain(&mut self, mut keep: impl FnMut(&T) -> bool) {
        let mut kept = 0;
        for i in 0..self.len {
            if keep(&self[i]) {
                self[kept] = self[i];
                kept += 1;
            }
        }
        self.truncate(kept);
    }

    /// Gives memory past the end back. Large arrays keep the address range, so
    /// appending later costs new pages but no copy.
    pub fn shrink_to_fit(&mut self) {
        if self.len == 0 {
            *self = Self::new();
        } else if self.mapped == 0 {
            if self.len < self.cap {
                self.set_capacity(self.len);
            }
        } else {
            let bytes = |n: usize| round_up(n * Self::SIZE).unwrap_or(self.mapped).min(self.mapped);
            let (keep, used) = (bytes(self.len), bytes(self.high.max(self.len)));
            // SAFETY: `keep..used` are whole pages of our mapping past the
            // last element.
            if used > keep && unsafe { renew(self.ptr.as_ptr().cast::<u8>().add(keep), used - keep) } {
                self.high = self.len;
            }
        }
    }

    /// Tells the system that this memory will not be used for a while, so that
    /// it can move it out first. The contents stay; the next access reads them
    /// back. Returns whether the system took the hint.
    ///
    /// Linux: `MADV_PAGEOUT` (5.4 and later; to swap or zram at once), else
    /// `MADV_COLD`. macOS has the call, but it answers `ENOTSUP` to ordinary
    /// programs, and pages in its own compressor still count in full in the
    /// footprint: there, [freeze](crate::Freeze) instead.
    pub fn page_out(&self) -> bool {
        #[cfg(target_os = "linux")]
        if self.mapped != 0 && self.len != 0 {
            let bytes = round_up(self.len * Self::SIZE).unwrap_or(0).min(self.mapped);
            return [libc::MADV_PAGEOUT, libc::MADV_COLD].into_iter().any(|advice| {
                // SAFETY: whole pages of our own mapping. Both hints leave the
                // contents of the memory as they are.
                unsafe { libc::madvise(self.ptr.as_ptr().cast(), bytes, advice) == 0 }
            });
        }
        false
    }

    /// The contents as bytes. Needs `&mut self` because padding is written.
    pub(crate) fn raw_bytes(&mut self) -> &[u8] {
        let bytes = self.len * Self::SIZE;
        let at = self.ptr.as_ptr().cast::<u8>();
        settle(at, bytes);
        // SAFETY: the first `len` elements, `bytes` in all, are allocated and
        // borrowed exclusively. `settle` made their padding defined, so each
        // byte is a valid `u8`. A `Copy` type has no interior mutability, so
        // nothing changes them while the result is borrowed.
        unsafe { std::slice::from_raw_parts(at, bytes) }
    }

    /// Empties the array and gives its memory back. A mapping keeps its
    /// address range, so that [`refill`](Self::refill) puts the elements back
    /// where they were.
    pub(crate) fn vacate(&mut self) {
        self.truncate(0);
        if self.mapped == 0 {
            *self = Self::new();
            return;
        }
        let used = round_up(self.high * Self::SIZE).unwrap_or(self.mapped).min(self.mapped);
        // SAFETY: whole pages of our mapping, which holds no element any more.
        if used > 0 && unsafe { renew(self.ptr.as_ptr().cast(), used) } {
            self.high = 0;
        }
    }

    /// Replaces the contents by `n` elements whose bytes `fill` writes. If
    /// `fill` returns false the array is empty afterwards.
    ///
    /// # Safety
    /// When `fill` returns true, the bytes must be those of `n` valid elements,
    /// as [`raw_bytes`](Self::raw_bytes) gave them.
    pub(crate) unsafe fn refill(&mut self, n: usize, fill: impl FnOnce(&mut [u8]) -> bool) -> bool {
        self.clear();
        if n > self.cap {
            self.set_capacity(n);
        }
        let (at, bytes) = (self.ptr.as_ptr().cast::<u8>(), n * Self::SIZE);
        if self.mapped == 0 || self.high != 0 {
            // SAFETY: `n <= cap`, so the block has room for `bytes`.
            unsafe { at.write_bytes(0, bytes) };
        }
        self.high = self.high.max(n);
        // SAFETY: allocated (as above), borrowed exclusively, and initialised:
        // zeroed here, or pages of the mapping that were never written.
        if !fill(unsafe { std::slice::from_raw_parts_mut(at, bytes) }) {
            return false;
        }
        settle(at, bytes);
        self.len = n;
        true
    }

    #[cold]
    #[inline(never)]
    fn grow(&mut self, need: usize) {
        let want = self.len.checked_add(need).expect("capacity overflow");
        // Doubling matters only on the heap; a mapping reserves more anyway.
        self.set_capacity(want.max(self.cap.saturating_mul(2)).max(4));
    }

    /// Moves to a block with room for at least `cap >= len` elements.
    fn set_capacity(&mut self, cap: usize) {
        let bytes = cap
            .checked_mul(Self::SIZE)
            .filter(|&b| b <= isize::MAX as usize / 2)
            .expect("capacity overflow");
        if bytes > HEAP_LIMIT {
            if let Some((ptr, mapped)) = Self::reserve_pages(bytes) {
                self.move_to_pages(ptr, mapped);
                return;
            }
            // No mapping to be had: the heap can still try.
        }
        let layout = Layout::array::<T>(cap).expect("capacity overflow");
        // SAFETY: the layout has a non-zero size (`cap > 0`, `SIZE > 0`).
        let Some(new) = NonNull::new(unsafe { std::alloc::alloc(layout) }.cast::<T>()) else {
            std::alloc::handle_alloc_error(layout);
        };
        // SAFETY: both blocks hold at least `len` elements and are distinct.
        unsafe { std::ptr::copy_nonoverlapping(self.ptr.as_ptr(), new.as_ptr(), self.len) };
        self.release();
        (self.ptr, self.cap, self.mapped, self.high) = (new, cap, 0, 0);
    }

    fn reserve_pages(bytes: usize) -> Option<(NonNull<T>, usize)> {
        let exact = round_up(bytes)?;
        let generous = exact.checked_mul(RESERVE_FACTOR);
        generous
            .and_then(|n| Some((map(n)?.cast(), n)))
            .or_else(|| Some((map(exact)?.cast(), exact)))
    }

    /// Copies the elements into a fresh mapping. Pages of an old mapping are
    /// released on the way, so at most [`MOVE_STEP`] bytes exist twice.
    fn move_to_pages(&mut self, new: NonNull<T>, mapped: usize) {
        let total = self.len * Self::SIZE;
        let (from, to) = (self.ptr.as_ptr().cast::<u8>(), new.as_ptr().cast::<u8>());
        let mut done = 0;
        while done < total {
            let n = MOVE_STEP.min(total - done);
            // SAFETY: `done + n <= total`, which both blocks hold. They are
            // distinct. MOVE_STEP is a multiple of every page size in use, so
            // a full step consists of whole pages that are not read again.
            unsafe {
                std::ptr::copy_nonoverlapping(from.add(done), to.add(done), n);
                if self.mapped != 0 && n == MOVE_STEP {
                    unmap(from.add(done), n);
                }
            }
            done += n;
        }
        if self.mapped == 0 {
            self.release();
        } else {
            let gone = total / MOVE_STEP * MOVE_STEP;
            // SAFETY: the rest of the old mapping; it is replaced just below.
            unsafe { unmap(from.add(gone), self.mapped - gone) };
        }
        (self.ptr, self.cap, self.mapped, self.high) = (new, mapped / Self::SIZE, mapped, 0);
    }

    /// Frees the current block. The caller replaces it or drops `self`.
    fn release(&mut self) {
        if self.mapped != 0 {
            // SAFETY: the whole mapping, made by `map` and owned by `self`.
            unsafe { unmap(self.ptr.as_ptr().cast(), self.mapped) };
        } else if self.cap != 0 {
            // SAFETY: allocated in `set_capacity` with this very layout.
            unsafe {
                let layout = Layout::from_size_align_unchecked(self.cap * Self::SIZE, align_of::<T>());
                std::alloc::dealloc(self.ptr.as_ptr().cast(), layout);
            }
        }
    }
}

/// Integers, for which zeroed memory is a value.
trait Zero: Copy {}
impl Zero for u8 {}
impl Zero for u32 {}

fn zeroed<T: Zero>(n: usize) -> PageVec<T> {
    let mut v = PageVec::<T>::with_capacity(n);
    if v.mapped == 0 && n > 0 {
        // SAFETY: the heap block has room for `n` elements.
        unsafe { v.ptr.as_ptr().write_bytes(0, n) };
    }
    // The pages of a mapping that was just made are zero, so the first
    // `n <= cap` elements are initialized either way; zero is a valid `T`.
    v.len = n;
    v
}

impl PageVec<u8> {
    /// `n` zeros. Large arrays cost nothing until they are written.
    pub fn zeroed(n: usize) -> Self {
        zeroed(n)
    }
}

impl PageVec<u32> {
    /// `n` zeros. Large arrays cost nothing until they are written.
    pub fn zeroed(n: usize) -> Self {
        zeroed(n)
    }

    /// The elements as atomics, for several threads to fill in.
    pub fn as_atomic(&mut self) -> &[AtomicU32] {
        const { assert!(align_of::<AtomicU32>() == align_of::<u32>()) };
        // SAFETY: both types have the same size and alignment (see above), and
        // the elements are initialised. The exclusive borrow lasts as long as
        // the result, so there is no other access than through the atomics.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr().cast(), self.len) }
    }
}

impl<T: Copy> Drop for PageVec<T> {
    fn drop(&mut self) {
        self.release();
    }
}

impl<T: Copy> Deref for PageVec<T> {
    type Target = [T];

    #[inline]
    fn deref(&self) -> &[T] {
        // SAFETY: the first `len` elements are initialised, `ptr` is aligned
        // (dangling only when `len == 0`), and `&self` keeps them unchanged.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }
}

impl<T: Copy> DerefMut for PageVec<T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut [T] {
        // SAFETY: as in `deref`; `&mut self` makes the access exclusive.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }
}

impl<T: Copy> Default for PageVec<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Copy> Clone for PageVec<T> {
    fn clone(&self) -> Self {
        Self::from(&**self)
    }
}

impl<T: Copy> From<&[T]> for PageVec<T> {
    fn from(items: &[T]) -> Self {
        let mut v = Self::with_capacity(items.len());
        v.extend_from_slice(items);
        v
    }
}

impl<T: Copy> FromIterator<T> for PageVec<T> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        let mut v = Self::new();
        v.extend(iter);
        v
    }
}

impl<T: Copy> Extend<T> for PageVec<T> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, iter: I) {
        let iter = iter.into_iter();
        self.reserve(iter.size_hint().0);
        for item in iter {
            self.push(item);
        }
    }
}

impl<'a, T: Copy> IntoIterator for &'a PageVec<T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a, T: Copy> IntoIterator for &'a mut PageVec<T> {
    type Item = &'a mut T;
    type IntoIter = std::slice::IterMut<'a, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

impl<T: Copy + fmt::Debug> fmt::Debug for PageVec<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&**self, f)
    }
}

/// A growable string on a [`PageVec`]. Dereferences to `str`.
#[derive(Clone, Default)]
pub struct PageString {
    /// Always valid UTF-8.
    buf: PageVec<u8>,
}

impl PageString {
    /// An empty string. Allocates nothing.
    pub const fn new() -> Self {
        PageString {
            buf: PageVec::new(),
        }
    }

    /// An empty string with room for `n` bytes.
    pub fn with_capacity(n: usize) -> Self {
        PageString {
            buf: PageVec::with_capacity(n),
        }
    }

    /// Appends `s`.
    #[inline]
    pub fn push_str(&mut self, s: &str) {
        self.buf.extend_from_slice(s.as_bytes());
    }

    /// Appends a copy of `range` of this string. Panics unless the range is in
    /// bounds and on character boundaries.
    pub fn extend_from_within(&mut self, range: Range<usize>) {
        assert!(self.get(range.clone()).is_some());
        self.buf.extend_from_within(range);
    }

    /// Appends `n` NUL characters, as room for [`overwrite`](Self::overwrite).
    pub fn pad(&mut self, n: usize) {
        self.buf.resize(self.buf.len() + n, 0);
    }

    /// Replaces the `s.len()` bytes at `at` by `s`. Panics unless that range is
    /// in bounds and on character boundaries.
    pub fn overwrite(&mut self, at: usize, s: &str) {
        assert!(self.get(at..at + s.len()).is_some());
        self.buf[at..at + s.len()].copy_from_slice(s.as_bytes());
    }

    /// Shortens the string to `len` bytes. Panics unless that is a character
    /// boundary; does nothing if the string is shorter.
    pub fn truncate(&mut self, len: usize) {
        if len < self.buf.len() {
            assert!(self.is_char_boundary(len));
            self.buf.truncate(len);
        }
    }

    /// Bytes of memory held; see [`PageVec::bytes`].
    pub fn bytes_held(&self) -> usize {
        self.buf.bytes()
    }

    /// See [`PageVec::page_out`].
    pub fn page_out(&self) -> bool {
        self.buf.page_out()
    }

    pub(crate) fn buffer(&mut self) -> &mut PageVec<u8> {
        &mut self.buf
    }

    /// See [`PageVec::shrink_to_fit`].
    pub fn shrink_to_fit(&mut self) {
        self.buf.shrink_to_fit();
    }
}

impl Deref for PageString {
    type Target = str;

    #[inline]
    fn deref(&self) -> &str {
        // SAFETY: every method that changes `buf` appends whole strings, cuts
        // at character boundaries, or replaces one whole string by another.
        unsafe { std::str::from_utf8_unchecked(&self.buf) }
    }
}

impl fmt::Debug for PageString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&**self, f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn behaves_like_a_vec() {
        let mut a: PageVec<u64> = PageVec::new();
        let mut b: Vec<u64> = Vec::new();
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        for i in 0..60_000u64 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            match x % 100 {
                0 => {
                    let n = b.len() - b.len() / 50;
                    a.truncate(n);
                    b.truncate(n);
                }
                1 => {
                    let r = b.len() / 3..b.len() / 3 + (b.len() / 40);
                    a.extend_from_within(r.clone());
                    b.extend_from_within(r);
                }
                2 => {
                    a.shrink_to_fit();
                    b.shrink_to_fit();
                }
                3 => {
                    a.resize(b.len() + 9, i);
                    b.resize(b.len() + 9, i);
                }
                4 => assert_eq!(a.pop(), b.pop()),
                5 => {
                    a.insert(b.len() / 2, i);
                    b.insert(b.len() / 2, i);
                    assert_eq!(a.remove(b.len() / 3), b.remove(b.len() / 3));
                }
                6 => {
                    a.retain(|v| v % 97 != 0);
                    b.retain(|v| v % 97 != 0);
                }
                7..=22 => {
                    a.extend_from_slice(&[i; 11]);
                    b.extend_from_slice(&[i; 11]);
                }
                _ => {
                    a.push(i);
                    b.push(i);
                }
            }
            if i % 1000 == 0 {
                assert_eq!(*a, *b);
            }
        }
        assert_eq!(*a, *b);
        assert!(a.is_mapped());
        assert_eq!(*a.clone(), *b);
    }

    #[test]
    fn every_reservation_is_outgrown_without_loss() {
        // 32 KB, 1 MB and 16 MB are where the array moves.
        let v: PageVec<u32> = (0..10_000_000).collect();
        assert!(v.iter().enumerate().all(|(i, &x)| x == i as u32));
        assert!(v.bytes() <= 40_000_000 + page_size());
    }

    #[test]
    fn small_arrays_stay_on_the_heap() {
        let mut v: PageVec<u32> = PageVec::new();
        assert_eq!((v.bytes(), v.len()), (0, 0));
        v.extend(0..100);
        assert!(!v.is_mapped());
        v.shrink_to_fit();
        assert_eq!(v.bytes(), 400);
        v.clear();
        v.shrink_to_fit();
        assert_eq!(v.bytes(), 0);
        v.push(1);
        assert_eq!(*v, [1]);
    }

    #[test]
    fn shrinking_returns_pages_and_keeps_the_address() {
        let mut v: PageVec<u8> = PageVec::new();
        v.resize(8 << 20, 7);
        let (at, held) = (v.as_ptr(), v.bytes());
        assert_eq!(held, 8 << 20);
        v.truncate(100_000);
        assert_eq!(v.bytes(), held);
        v.shrink_to_fit();
        assert!(v.bytes() <= 100_000 + page_size());
        assert_eq!(v.as_ptr(), at);
        assert!(v.iter().all(|&b| b == 7));
        v.resize(1 << 20, 9);
        assert_eq!((v[99_999], v[100_000], v[(1 << 20) - 1]), (7, 9, 9));
        assert_eq!(v.as_ptr(), at);
    }

    #[test]
    fn renewed_pages_are_zero_and_the_rest_stays() {
        let page = page_size();
        let at = map(4 * page).unwrap().as_ptr();
        // SAFETY: a mapping of our own; all accesses are inside of it.
        unsafe {
            at.write_bytes(9, 4 * page);
            assert!(renew(at.add(page), 2 * page));
            let all = std::slice::from_raw_parts(at, 4 * page);
            for (i, part) in all.chunks(page).enumerate() {
                let want = if i == 1 || i == 2 { 0 } else { 9 };
                assert!(part.iter().all(|&b| b == want));
            }
            unmap(at, 4 * page);
        }
    }

    #[test]
    fn aligned_records_are_aligned() {
        #[derive(Clone, Copy)]
        #[repr(align(256))]
        struct Wide(u8);
        for n in [1, 100, 1000] {
            let v: PageVec<Wide> = (0..n).map(|i| Wide(i as u8)).collect();
            assert_eq!(v.as_ptr() as usize % 256, 0);
            assert!(v.iter().enumerate().all(|(i, w)| w.0 == i as u8));
        }
    }

    #[test]
    fn strings_stay_valid() {
        let mut s = PageString::new();
        s.push_str("aé");
        s.extend_from_within(1..3);
        s.pad(2);
        s.overwrite(5, "é");
        assert_eq!(&*s, "aééé");
        s.truncate(3);
        assert_eq!(&*s, "aé");
        assert!(std::panic::catch_unwind(move || s.truncate(2)).is_err());
    }
}
