//! Low disk-IO priority for the calling thread (#13194).
//!
//! Why: the daemon-start `disk_survey` warm pass walks every worktree (about
//! 36 GiB on the reference host). At normal priority that walk competes with
//! the operator's builds for the disk; macOS throttles a thread whose disk IO
//! policy is `IOPOL_THROTTLE`.
//! What: [`ThreadIoThrottle`], a guard that sets the calling thread's disk IO
//! policy to `IOPOL_THROTTLE` and restores the previous policy on drop, so a
//! blocking-pool thread goes back to the pool unchanged. Off macOS the guard
//! does nothing.
//! Test: `the_guard_throttles_the_thread_and_restores_it` (macOS only).

#[cfg(target_os = "macos")]
mod imp {
    // <sys/resource.h>; libc 0.2.186 binds neither the calls nor the constants.
    const IOPOL_TYPE_DISK: libc::c_int = 0;
    const IOPOL_SCOPE_THREAD: libc::c_int = 1;
    pub(super) const IOPOL_THROTTLE: libc::c_int = 3;

    unsafe extern "C" {
        fn setiopolicy_np(
            iotype: libc::c_int,
            scope: libc::c_int,
            policy: libc::c_int,
        ) -> libc::c_int;
        fn getiopolicy_np(iotype: libc::c_int, scope: libc::c_int) -> libc::c_int;
    }

    /// The calling thread's disk IO policy, or `None` when the call fails.
    pub(super) fn current() -> Option<libc::c_int> {
        // SAFETY: takes two integers by value and touches no caller memory.
        let policy = unsafe { getiopolicy_np(IOPOL_TYPE_DISK, IOPOL_SCOPE_THREAD) };
        (policy >= 0).then_some(policy)
    }

    /// Set the calling thread's disk IO policy; false when the call fails.
    pub(super) fn set(policy: libc::c_int) -> bool {
        // SAFETY: takes three integers by value and touches no caller memory.
        unsafe { setiopolicy_np(IOPOL_TYPE_DISK, IOPOL_SCOPE_THREAD, policy) == 0 }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    /// Placeholder; never compared against a real policy off macOS.
    pub(super) const IOPOL_THROTTLE: i32 = 3;

    /// No per-thread disk IO policy off macOS.
    pub(super) fn current() -> Option<i32> {
        None
    }

    /// No per-thread disk IO policy off macOS.
    pub(super) fn set(_policy: i32) -> bool {
        false
    }
}

/// Holds the calling thread at `IOPOL_THROTTLE` until dropped (#13194).
///
/// Why: a thread-scoped policy outlives the work that set it; a blocking-pool
/// thread must not carry a throttle into the next, unrelated task.
/// What: [`Self::engage`] reads the thread's policy, sets `IOPOL_THROTTLE`,
/// and keeps the old one; `Drop` restores it. A failed read or set leaves the
/// thread at normal priority and logs a warning on macOS. Must be dropped on
/// the thread that engaged it.
/// Test: `the_guard_throttles_the_thread_and_restores_it`.
#[derive(Debug)]
#[must_use = "the throttle lasts only while the guard lives"]
pub(crate) struct ThreadIoThrottle {
    /// The policy to restore on drop; `None` when nothing was changed.
    previous: Option<i32>,
}

impl ThreadIoThrottle {
    /// Throttle the calling thread's disk IO until the guard drops.
    pub(crate) fn engage() -> Self {
        let previous = imp::current();
        let engaged = previous.is_some() && imp::set(imp::IOPOL_THROTTLE);
        if engaged {
            debug_assert!(Self::thread_is_throttled(), "setiopolicy_np did not take");
        } else if cfg!(target_os = "macos") {
            tracing::warn!(
                "could not lower this thread's disk IO priority; it runs at normal priority"
            );
        }
        Self {
            previous: previous.filter(|_| engaged),
        }
    }

    /// Whether the calling thread's disk IO runs throttled. Always false off
    /// macOS.
    pub(crate) fn thread_is_throttled() -> bool {
        imp::current() == Some(imp::IOPOL_THROTTLE)
    }
}

impl Drop for ThreadIoThrottle {
    fn drop(&mut self) {
        if let Some(previous) = self.previous
            && !imp::set(previous)
        {
            tracing::warn!("could not restore this thread's disk IO priority");
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    /// #13194 criterion 3: the guard throttles the thread it runs on and
    /// hands the thread back at its old policy.
    #[test]
    fn the_guard_throttles_the_thread_and_restores_it() {
        std::thread::spawn(|| {
            let before = imp::current().expect("read the thread's disk IO policy");
            assert_ne!(
                before,
                imp::IOPOL_THROTTLE,
                "a fresh thread is not throttled"
            );
            {
                let _guard = ThreadIoThrottle::engage();
                assert!(ThreadIoThrottle::thread_is_throttled());
            }
            assert_eq!(imp::current(), Some(before), "the old policy is restored");
            assert!(!ThreadIoThrottle::thread_is_throttled());
        })
        .join()
        .expect("the test thread");
    }
}
