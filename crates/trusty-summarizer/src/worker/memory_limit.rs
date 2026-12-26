//! The worker's own memory limit.
//!
//! Why (#14382): a document that needs more memory than the limit is refused
//! and costs one file, on macOS too, which enforces no limit per process.
//!
//! What: [`LimitedAlloc`] is the worker's global allocator. It passes every
//! call to the system allocator and counts the bytes in use, on all threads.
//! An allocation that would pass the limit is not made: the process writes
//! one line to stderr and ends with [`MEMORY_LIMIT_EXIT`], which the host
//! reports as `worker_memory_limit`. It ends rather than panics, because a
//! parser may catch a panic and answer with part of a document.
//!
//! - The count never passes the limit, however many threads allocate: a
//!   thread adds to it only in one atomic step that also checks the limit.
//! - Not counted: thread stacks, the binary itself, memory taken by C code,
//!   what the system allocator keeps for later use, and the second copy it
//!   may hold while it moves a growing block. The process can therefore hold
//!   more than the limit.
//! - Targets: Unix. Elsewhere the limit also ends the process, but by an
//!   abort with no line, so the host reports `worker_crashed`.
//!
//! Test: `mod tests` here; `tests/memory_limit.rs` (a process that stops);
//! `workers/summarizer-convert/tests/memory_limit.rs` (the real worker)

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

/// The limit when no other is set, in MB (1024 x 1024 bytes).
pub const DEFAULT_MEMORY_LIMIT_MB: u64 = 512;

/// The environment variable that hands the worker its limit, in MB. A worker
/// from before #14382 ignores it and has no limit.
pub const MEMORY_LIMIT_ENV: &str = "TRUSTY_CONVERT_MEMORY_LIMIT_MB";

/// The exit status of a worker that stopped at its memory limit.
pub const MEMORY_LIMIT_EXIT: i32 = 86;

const MB: usize = 1024 * 1024;

/// The system allocator with a limit on the bytes in use.
#[derive(Debug)]
pub struct LimitedAlloc {
    used: AtomicUsize,
    limit: AtomicUsize,
}

impl LimitedAlloc {
    /// An allocator with the default limit.
    #[allow(clippy::new_without_default)] // Only a `static` holds one.
    pub const fn new() -> Self {
        LimitedAlloc {
            used: AtomicUsize::new(0),
            limit: AtomicUsize::new(DEFAULT_MEMORY_LIMIT_MB as usize * MB),
        }
    }

    /// Takes the limit from [`MEMORY_LIMIT_ENV`]; unset leaves the default.
    ///
    /// Errors: a value that is not a whole number of MB from 1 up to the
    /// address space. The caller must then stop, not go on with a limit
    /// nobody asked for.
    /// Test: `the_setting_is_a_whole_number_of_mb_from_1`
    pub fn limit_from_env(&self) -> Result<(), String> {
        let Some(value) = std::env::var_os(MEMORY_LIMIT_ENV) else {
            return Ok(());
        };
        let bytes = value.to_str().and_then(limit_bytes).ok_or_else(|| {
            format!("{MEMORY_LIMIT_ENV} must be a whole number of MB, at least 1, not {value:?}")
        })?;
        self.limit.store(bytes, Relaxed);
        Ok(())
    }

    /// Counts `size` more bytes, unless they would pass the limit.
    fn take(&self, size: usize) -> bool {
        let limit = self.limit.load(Relaxed);
        self.used
            .fetch_update(Relaxed, Relaxed, |used| {
                used.checked_add(size).filter(|total| *total <= limit)
            })
            .is_ok()
    }

    /// Counts `size` bytes that [`Self::take`] counted as free again.
    fn give(&self, size: usize) {
        self.used.fetch_sub(size, Relaxed);
    }

    /// Counts `size` bytes, then allocates them. Stops at the limit; when the
    /// system allocator fails, nothing stays counted.
    fn counted(&self, size: usize, allocate: impl FnOnce() -> *mut u8) -> *mut u8 {
        if !self.take(size) {
            stop(self.limit.load(Relaxed));
        }
        let block = allocate();
        if block.is_null() {
            self.give(size);
        }
        block
    }
}

// SAFETY: every call goes to `System` with the caller's own arguments, and
// its result is returned unchanged; the counting touches neither. No method
// unwinds or allocates.
unsafe impl GlobalAlloc for LimitedAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller upholds `alloc`'s contract for `layout`.
        self.counted(layout.size(), || unsafe { System.alloc(layout) })
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller upholds `alloc_zeroed`'s contract for `layout`.
        self.counted(layout.size(), || unsafe { System.alloc_zeroed(layout) })
    }

    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        // SAFETY: `block` came from `System` with this `layout`.
        unsafe { System.dealloc(block, layout) };
        self.give(layout.size());
    }

    unsafe fn realloc(&self, block: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: `block` came from `System` with this `layout`, and the
        // caller upholds `realloc`'s contract for `new_size`.
        let resize = || unsafe { System.realloc(block, layout, new_size) };
        if new_size >= layout.size() {
            return self.counted(new_size - layout.size(), resize);
        }
        let moved = resize();
        if !moved.is_null() {
            self.give(layout.size() - new_size);
        }
        moved
    }
}

/// The limit in bytes for a setting in MB, or `None` for one that is not a
/// limit.
fn limit_bytes(mb: &str) -> Option<usize> {
    let mb: usize = mb.parse().ok()?;
    mb.checked_mul(MB).filter(|bytes| *bytes > 0)
}

/// Ends the process at once.
///
/// Why: it runs inside an allocation, so it may hold any lock, and a second
/// thread may be here too.
/// What: allocates nothing, takes no lock, runs no exit handler and flushes
/// no output. The line goes out in one write, and only when stderr has room.
/// Test: `tests/memory_limit.rs`
#[cfg(unix)]
#[cold]
fn stop(limit: usize) -> ! {
    use std::io::Write;
    let mut line = [0u8; 128];
    let mut rest = &mut line[..];
    // Integers are formatted without an allocation, and it fits.
    let _ = writeln!(
        rest,
        "stopped: more memory needed than the limit of {} MB",
        limit / MB
    );
    let len = 128 - rest.len();
    let mut stderr = libc::pollfd {
        fd: libc::STDERR_FILENO,
        events: libc::POLLOUT,
        revents: 0,
    };
    // SAFETY: `stderr` is one valid pollfd and the first `len` bytes of
    // `line` are valid, each for the whole call. `_exit` has no
    // preconditions and does not return.
    unsafe {
        if libc::poll(&mut stderr, 1, 0) > 0 {
            libc::write(libc::STDERR_FILENO, line.as_ptr().cast(), len);
        }
        libc::_exit(MEMORY_LIMIT_EXIT)
    }
}

/// Ends the process at once; see the module doc, "Targets".
#[cfg(not(unix))]
#[cold]
fn stop(_limit: usize) -> ! {
    std::process::abort()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_limit(limit: usize) -> LimitedAlloc {
        LimitedAlloc {
            used: AtomicUsize::new(0),
            limit: AtomicUsize::new(limit),
        }
    }

    fn used(a: &LimitedAlloc) -> usize {
        a.used.load(Relaxed)
    }

    #[test]
    fn every_kind_of_call_counts_exactly_its_bytes() {
        let a = with_limit(10_000);
        let of = |size| Layout::from_size_align(size, 8).unwrap();
        // SAFETY: each block is used with the layout it was last given, and
        // freed once.
        unsafe {
            let p = a.alloc(of(100));
            let z = a.alloc_zeroed(of(1000));
            assert_eq!((used(&a), *z.add(999)), (1100, 0));
            let p = a.realloc(p, of(100), 5000);
            assert_eq!(used(&a), 6000);
            let p = a.realloc(p, of(5000), 40);
            assert_eq!(used(&a), 1040);
            a.dealloc(p, of(40));
            a.dealloc(z, of(1000));
        }
        assert_eq!(used(&a), 0);
    }

    /// Half the address space: the system allocator refuses it.
    #[test]
    fn a_failed_system_allocation_is_not_counted() {
        let a = with_limit(usize::MAX);
        let (small, huge) = (
            Layout::from_size_align(64, 8).unwrap(),
            Layout::from_size_align(isize::MAX as usize - 63, 8).unwrap(),
        );
        // SAFETY: valid layouts; `p` stays valid after the failed `realloc`
        // and is freed once with its own layout.
        unsafe {
            assert!(a.alloc(huge).is_null());
            assert!(a.alloc_zeroed(huge).is_null());
            assert_eq!(used(&a), 0);
            let p = a.alloc(small);
            assert!(a.realloc(p, small, huge.size()).is_null());
            assert_eq!(used(&a), 64);
            a.dealloc(p, small);
        }
        assert_eq!(used(&a), 0);
    }

    #[test]
    fn the_count_reaches_the_limit_and_never_passes_or_wraps() {
        let a = with_limit(100);
        assert!(a.take(100));
        assert!(!a.take(1));
        assert!(!a.take(usize::MAX));
        assert_eq!(used(&a), 100);
        a.give(1);
        assert!(a.take(1));
        let a = with_limit(usize::MAX);
        assert!(a.take(usize::MAX) && !a.take(1));
        assert_eq!(used(&a), usize::MAX);
    }

    /// Eight threads want 8000 bytes of 1000: together they get 1000.
    #[test]
    fn threads_together_get_the_limit_and_no_more() {
        let a = with_limit(1000);
        let got: usize = std::thread::scope(|s| {
            let threads: Vec<_> = (0..8)
                .map(|_| s.spawn(|| (0..1000).filter(|_| a.take(1)).count()))
                .collect();
            threads.into_iter().map(|t| t.join().unwrap()).sum()
        });
        assert_eq!((got, used(&a)), (1000, 1000));
    }

    #[test]
    fn the_setting_is_a_whole_number_of_mb_from_1() {
        assert_eq!(limit_bytes("1"), Some(MB));
        assert_eq!(limit_bytes("512"), Some(512 * MB));
        let too_big = usize::MAX.to_string();
        for bad in ["", "0", "-1", "1.5", "512MB", " 512", "none", &too_big] {
            assert_eq!(limit_bytes(bad), None, "{bad:?}");
        }
    }
}
