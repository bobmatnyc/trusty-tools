//! Open-file soft limit raise at console startup (#12717 step 4a).
//!
//! The console hosts the dashboard server, which holds many sockets and files
//! open at once; the macOS default soft limit of 256 is too low for it.

use std::io;

/// Soft limit the console asks for.
pub const NOFILE_TARGET: libc::rlim_t = 8192;

/// Why: the decision is separated from the syscall so it is testable alone.
/// What: returns the soft limit to set, or `None` when no change is needed.
/// The target is `min(NOFILE_TARGET, hard)`, with an unlimited hard limit
/// counting as `NOFILE_TARGET`. A soft limit at or above the target (or
/// unlimited) is never lowered.
/// Test: `target_raises_low_soft_limit`, `target_never_lowers_soft_limit`,
/// `target_is_capped_by_hard_limit`, `target_treats_unlimited_hard_as_target`,
/// `target_leaves_soft_already_at_target`.
pub fn nofile_target(soft: libc::rlim_t, hard: libc::rlim_t) -> Option<libc::rlim_t> {
    let want = if hard == libc::RLIM_INFINITY {
        NOFILE_TARGET
    } else {
        NOFILE_TARGET.min(hard)
    };
    (soft != libc::RLIM_INFINITY && soft < want).then_some(want)
}

/// Why: the syscalls are injected so a refused `setrlimit` can be simulated.
/// What: reads `(soft, hard)` with `get`, and when [`nofile_target`] asks for
/// a change calls `set(new_soft, hard)`, so the hard limit is never changed.
/// Returns the new soft limit, or a one-line message on a syscall failure.
/// Test: `raise_with_sets_target_and_keeps_hard`,
/// `raise_with_skips_set_when_no_change`, `raise_with_reports_refused_set`,
/// `raise_with_reports_failed_get`.
pub fn raise_with(
    get: impl FnOnce() -> io::Result<(libc::rlim_t, libc::rlim_t)>,
    set: impl FnOnce(libc::rlim_t, libc::rlim_t) -> io::Result<()>,
) -> Result<Option<libc::rlim_t>, String> {
    let (soft, hard) = get().map_err(|e| format!("getrlimit(RLIMIT_NOFILE) failed: {e}"))?;
    let Some(new_soft) = nofile_target(soft, hard) else {
        return Ok(None);
    };
    set(new_soft, hard).map_err(|e| format!("setrlimit(RLIMIT_NOFILE, {new_soft}) failed: {e}"))?;
    Ok(Some(new_soft))
}

fn sys_get() -> io::Result<(libc::rlim_t, libc::rlim_t)> {
    let mut lim = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `lim` is a valid, writable `rlimit` for the call's duration.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((lim.rlim_cur, lim.rlim_max))
}

fn sys_set(soft: libc::rlim_t, hard: libc::rlim_t) -> io::Result<()> {
    let lim = libc::rlimit {
        rlim_cur: soft,
        rlim_max: hard,
    };
    // SAFETY: `lim` is a valid `rlimit` for the call's duration.
    if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &lim) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Why: a macOS-default 256 descriptors starves the dashboard server (#12717).
/// What: raises the `RLIMIT_NOFILE` soft limit to `min(8192, hard)` through
/// [`raise_with`]. Fail-soft by design (the dashboard script does the same):
/// on a syscall failure it writes one stderr line and returns, so the console
/// still starts. Never panics, never exits.
/// Test: the `raise_with_*` tests cover the injected paths; the pure decision
/// is covered by the `target_*` tests.
pub fn raise_nofile_soft_limit() {
    if let Err(msg) = raise_with(sys_get, sys_set) {
        eprintln!("trusty-console: could not raise the open-file limit: {msg}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INF: libc::rlim_t = libc::RLIM_INFINITY;

    #[test]
    fn target_raises_low_soft_limit() {
        assert_eq!(nofile_target(256, 10240), Some(8192));
    }

    #[test]
    fn target_never_lowers_soft_limit() {
        assert_eq!(nofile_target(16384, 20000), None);
        assert_eq!(nofile_target(INF, INF), None);
    }

    #[test]
    fn target_is_capped_by_hard_limit() {
        assert_eq!(nofile_target(256, 4096), Some(4096));
    }

    #[test]
    fn target_treats_unlimited_hard_as_target() {
        assert_eq!(nofile_target(256, INF), Some(8192));
    }

    #[test]
    fn target_leaves_soft_already_at_target() {
        assert_eq!(nofile_target(8192, 10240), None);
    }

    #[test]
    fn raise_with_sets_target_and_keeps_hard() {
        let mut seen = None;
        let out = raise_with(
            || Ok((256, 10240)),
            |s, h| {
                seen = Some((s, h));
                Ok(())
            },
        );
        assert_eq!(out, Ok(Some(8192)));
        assert_eq!(seen, Some((8192, 10240)));
    }

    #[test]
    fn raise_with_skips_set_when_no_change() {
        let out = raise_with(|| Ok((16384, 20000)), |_, _| panic!("set must not run"));
        assert_eq!(out, Ok(None));
    }

    #[test]
    fn raise_with_reports_refused_set() {
        let out = raise_with(
            || Ok((256, 10240)),
            |_, _| Err(io::Error::from(io::ErrorKind::PermissionDenied)),
        );
        let msg = out.expect_err("a refused setrlimit is reported, not raised");
        assert!(
            msg.starts_with("setrlimit(RLIMIT_NOFILE, 8192) failed"),
            "{msg}"
        );
        assert!(!msg.contains('\n'), "the warning is one line: {msg}");
    }

    #[test]
    fn raise_with_reports_failed_get() {
        let out = raise_with(
            || Err(io::Error::from(io::ErrorKind::Other)),
            |_, _| panic!("set must not run"),
        );
        assert!(out.expect_err("get failure").starts_with("getrlimit"));
    }
}
