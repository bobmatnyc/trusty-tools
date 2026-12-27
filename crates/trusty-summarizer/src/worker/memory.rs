//! How much memory a worker process holds, and when that is too much.
//!
//! Why (#14377): the host replaces a worker that keeps too much after a
//! document ([`crate::worker::host`]), so it needs one figure per system that
//! means the same thing: memory only this process keeps in use, which ending
//! it gives back.
//!
//! What: [`MemoryWatch`] compares [`held_bytes`] with a threshold. That
//! figure counts the process's own data pages, including the ones the system
//! moved to compressed memory or swap, and leaves out the unmodified pages of
//! the binary and its libraries, which every worker shares.
//!
//! - macOS: the physical footprint (`ri_phys_footprint`), the figure
//!   Activity Monitor shows. The resident size omits compressed pages and
//!   includes shared ones.
//! - Linux: `RssAnon` plus `VmSwap` from `/proc/<pid>/status`. `VmRSS` would
//!   omit swapped pages and include shared ones.
//! - Elsewhere: an `Unsupported` error; the host then keeps its workers, as
//!   it did before, and says so.
//!
//! The two figures are not identical: macOS also counts the process's page
//! tables, which are small against the host's threshold.
//! Test: `a_live_process_holds_memory_and_a_missing_one_is_an_error`,
//! `linux_figure_is_anonymous_plus_swapped`

use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};

/// A worker holding more than this after a document is replaced.
///
/// Why: the memory a conversion frees stays with the process, on macOS
/// without an upper bound, so a reused worker grows from file to file.
/// What: 64 MiB. Over 475 ordinary documents that starts about 22 workers,
/// at about 8 ms each; 32 MiB starts twice as many for the same peak. A
/// document that takes a fresh worker past it costs one start per document,
/// never more: a worker is started only when a document asks for one.
pub(crate) const RECYCLE_ABOVE: u64 = 64 * 1024 * 1024;

/// One converter's threshold and reading; tests put their own in.
pub(crate) struct MemoryWatch {
    pub(crate) above: u64,
    pub(crate) held: fn(u32) -> io::Result<u64>,
    /// Whether a failed reading was reported.
    pub(crate) warned: AtomicBool,
}

impl Default for MemoryWatch {
    fn default() -> Self {
        MemoryWatch {
            above: RECYCLE_ABOVE,
            held: held_bytes,
            warned: AtomicBool::new(false),
        }
    }
}

impl MemoryWatch {
    /// Whether the idle worker `pid` holds too much memory to be reused.
    ///
    /// Why: see [`RECYCLE_ABOVE`].
    /// What: reads the memory it holds now. When that cannot be read the
    /// answer is no, so the worker stays in use, and the first failure
    /// prints a warning on stderr (`server.log` for the warm server).
    /// Test: `a_worker_above_the_threshold_is_replaced_and_its_process_ends`,
    /// `a_worker_below_the_threshold_is_kept`,
    /// `many_documents_keep_the_idle_worker_at_or_below_the_threshold`,
    /// `an_unreadable_figure_keeps_the_worker_and_warns_once`
    pub(crate) fn outgrown(&self, pid: u32) -> bool {
        match (self.held)(pid) {
            Ok(held) => held > self.above,
            Err(e) => {
                if !self.warned.swap(true, Ordering::Relaxed) {
                    // Not `eprintln!`: it panics on a closed stderr, and the
                    // answer in hand would be lost.
                    let _ = writeln!(
                        io::stderr(),
                        "trusty-summarizer: warning: cannot read the converter worker's memory use ({e}); workers are not replaced as they grow"
                    );
                }
                false
            }
        }
    }
}

/// The bytes process `pid` holds; see the module doc.
///
/// Errors: no such process, no permission, or a system with no reading.
#[cfg(target_os = "macos")]
pub(crate) fn held_bytes(pid: u32) -> io::Result<u64> {
    let mut info = std::mem::MaybeUninit::<libc::rusage_info_v0>::zeroed();
    // SAFETY: `RUSAGE_INFO_V0` makes the kernel write one `rusage_info_v0`,
    // and `info` is a valid, aligned buffer of that type for the whole call.
    let status = unsafe {
        libc::proc_pid_rusage(
            pid as libc::c_int,
            libc::RUSAGE_INFO_V0,
            info.as_mut_ptr().cast(),
        )
    };
    if status != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: zeroed above, and all-zero bytes are a valid `rusage_info_v0`
    // (integers and a byte array only).
    Ok(unsafe { info.assume_init() }.ri_phys_footprint)
}

/// The bytes process `pid` holds; see the module doc.
///
/// Errors: no such process, no permission, or a system with no reading.
#[cfg(target_os = "linux")]
pub(crate) fn held_bytes(pid: u32) -> io::Result<u64> {
    held_in_status(&std::fs::read_to_string(format!("/proc/{pid}/status"))?)
}

/// The bytes process `pid` holds; see the module doc.
///
/// Errors: always, because this system has no reading.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn held_bytes(_pid: u32) -> io::Result<u64> {
    Err(io::ErrorKind::Unsupported.into())
}

/// `RssAnon` plus `VmSwap` of a `/proc/<pid>/status` text, in bytes. An
/// exited process has neither line, which is an error, not zero.
#[cfg(any(target_os = "linux", test))]
fn held_in_status(status: &str) -> io::Result<u64> {
    let kb = |name: &str| {
        status
            .lines()
            .find_map(|l| {
                l.strip_prefix(name)?
                    .split_whitespace()
                    .next()?
                    .parse()
                    .ok()
            })
            .ok_or_else(|| io::Error::other(format!("no {name} in the process status")))
    };
    let (anon, swap): (u64, u64) = (kb("RssAnon:")?, kb("VmSwap:")?);
    Ok((anon + swap) * 1024)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_live_process_holds_memory_and_a_missing_one_is_an_error() {
        let before = held_bytes(std::process::id()).unwrap();
        // Written pages, so both systems count them.
        let block = std::hint::black_box(vec![1u8; 32 << 20]);
        let after = held_bytes(std::process::id()).unwrap();
        assert!(after > before + (16 << 20), "{before} then {after}");
        drop(block);
        assert!(held_bytes(i32::MAX as u32).is_err());
    }

    #[test]
    fn linux_figure_is_anonymous_plus_swapped() {
        let status = "Name:\tworker\nVmRSS:\t  9000 kB\nRssAnon:\t  3000 kB\nRssFile:\t  6000 kB\nVmSwap:\t  50 kB\n";
        assert_eq!(held_in_status(status).unwrap(), 3050 * 1024);
        // An exited process that is not yet collected.
        assert!(held_in_status("Name:\tworker\nState:\tZ (zombie)\n").is_err());
    }
}
