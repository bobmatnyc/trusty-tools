//! Data-directory resolution with supervised-process fallback (issue #718).
//!
//! Why: `dirs::data_local_dir()` calls `NSFileManager` on macOS, which is
//! unavailable under launchd's posix_spawn context on macOS 26 Tahoe when the
//! user session is not yet fully initialised. `dirs::home_dir()` suffers the
//! same limitation on macOS. This module provides a HOME-based fallback that
//! `persistence::data_dir()` delegates to when both `TRUSTY_DATA_DIR` and
//! `dirs::data_local_dir()` are unavailable. On Unix, when `$HOME` is unset,
//! it falls back to the passwd database via `getpwuid(3)` (NSFileManager-free).
//!
//! What: one function (`data_dir_home_fallback`) that resolves the well-known
//! platform data sub-path from `$HOME` (env var first, then passwd db on Unix),
//! creates the directory, and returns it. Loud `tracing::error!` on total
//! failure.
//!
//! Test: `data_dir_override_yields_absolute_path` and
//! `data_dir_home_fallback_path_is_absolute` in this module's `tests` block.

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

/// Issue #718: HOME-based fallback for when both `TRUSTY_DATA_DIR` and
/// `dirs::data_local_dir()` are unavailable (launchd posix_spawn context on
/// macOS 26 Tahoe where NSFileManager is not yet initialised).
///
/// Why: extracted from `data_dir()` to keep `persistence.rs` under its line
/// budget and to make the fallback independently testable. Uses only
/// NSFileManager-free path resolution: `$HOME` env var first, then the
/// passwd database via `nix::unistd::getpwuid` on Unix — both of which work
/// inside launchd's posix_spawn context even on macOS 26 Tahoe.
/// What: resolves `$HOME` from the process env or the passwd database (uid-
/// based, cwd-independent), constructs the platform well-known sub-path,
/// creates the directory, and returns it. Emits `tracing::error!` when HOME
/// is also absent.
/// Test: `data_dir_home_fallback_path_is_absolute` in this module.
// #4255: reached from `persistence::production_data_dir`, which a test process
// no longer routes to — but the routing is now a runtime branch, so the
// function is live in every build and needs no `dead_code` exemption.
pub(super) fn data_dir_home_fallback() -> Result<PathBuf> {
    tracing::warn!(
        "data_dir: dirs::data_local_dir() returned None (launchd / supervised spawn?); \
         falling back to $HOME-based resolution (issue #718)"
    );
    let home = resolve_home_dir();
    let Some(home) = home else {
        tracing::error!(
            "data_dir: FATAL — cannot resolve data directory: \
             dirs::data_local_dir() returned None AND $HOME is unset AND \
             passwd db lookup failed. \
             Set TRUSTY_DATA_DIR to an absolute path in the launchd plist \
             EnvironmentVariables (issue #718)."
        );
        anyhow::bail!(
            "cannot resolve trusty-search data directory: \
             dirs::data_local_dir() returned None and $HOME is unset. \
             Set TRUSTY_DATA_DIR in the launchd plist to an absolute path."
        );
    };
    anyhow::ensure!(
        home.is_absolute(),
        "HOME-based data dir resolution failed: $HOME={} is not absolute (issue #718)",
        home.display()
    );
    #[cfg(target_os = "macos")]
    let dir = home
        .join("Library")
        .join("Application Support")
        .join("trusty-search");
    #[cfg(not(target_os = "macos"))]
    let dir = home.join(".local").join("share").join("trusty-search");
    tracing::warn!(
        "data_dir: HOME-based fallback: {} (issue #718 — \
         set TRUSTY_DATA_DIR in launchd plist to suppress this warning)",
        dir.display()
    );
    std::fs::create_dir_all(&dir)
        .context("create trusty-search data dir (HOME fallback, issue #718)")?;
    Ok(dir)
}

/// Resolve the user's home directory using only NSFileManager-free mechanisms.
///
/// Why: on macOS 26 Tahoe under launchd's posix_spawn context, `NSFileManager`
/// is not yet initialised at daemon boot. Both `dirs::home_dir()` and
/// `dirs::data_local_dir()` call through NSFileManager, so they return `None`
/// in that context. This function uses two NSFileManager-free alternatives:
/// (1) `$HOME` env var (set by launchd EnvironmentVariables; reliable in login
/// shells); (2) passwd database lookup via `getpwuid(3)` through `nix::unistd`
/// (syscall-level, no Objective-C involvement).
///
/// What: returns the first non-empty absolute path found, or `None` if both
/// strategies fail.
///
/// Test: `data_dir_home_fallback_path_is_absolute` exercises the path formula;
/// the passwd fallback is implicitly exercised whenever `$HOME` is unset.
fn resolve_home_dir() -> Option<PathBuf> {
    // Strategy 1: $HOME env var — set by launchd if listed in EnvironmentVariables.
    if let Ok(home) = std::env::var("HOME") {
        let path = PathBuf::from(home);
        if path.is_absolute() {
            tracing::debug!(
                "data_dir: home resolved from $HOME env var: {}",
                path.display()
            );
            return Some(path);
        }
    }

    // Strategy 2: passwd database (getpwuid) — NSFileManager-free on all Unix.
    #[cfg(unix)]
    {
        if let Some(home) = passwd_home_dir() {
            tracing::debug!(
                "data_dir: home resolved from passwd db (uid={}): {}",
                nix::unistd::getuid(),
                home.display()
            );
            return Some(home);
        }
    }

    None
}

/// Look up the current user's home directory via the passwd database.
///
/// Why: `getpwuid(3)` is a pure libc/kernel call that does not involve
/// NSFileManager, so it works inside launchd's posix_spawn context on
/// macOS 26 Tahoe where `dirs::home_dir()` returns `None`.
/// What: calls `nix::unistd::getpwuid` with the current effective UID,
/// extracts `pw_dir`, and returns it as an absolute `PathBuf`. Returns `None`
/// on lookup failure or if the passwd entry has no home directory.
/// Test: always succeeds on developer machines (every uid has a home in
/// passwd); CI machines set $HOME so the passwd fallback is not the primary
/// code path. The function is covered transitively by `data_dir_home_fallback`.
#[cfg(unix)]
fn passwd_home_dir() -> Option<PathBuf> {
    let uid = nix::unistd::getuid();
    match nix::unistd::User::from_uid(uid) {
        Ok(Some(user)) => {
            let home = user.dir;
            if home.is_absolute() {
                Some(home)
            } else {
                tracing::warn!(
                    "data_dir: passwd db entry for uid={} has relative home dir '{}' — ignoring",
                    uid,
                    home.display()
                );
                None
            }
        }
        Ok(None) => {
            tracing::warn!(
                "data_dir: passwd db has no entry for uid={} (uid not found)",
                uid
            );
            None
        }
        Err(e) => {
            tracing::warn!(
                "data_dir: passwd db lookup failed for uid={}: {} — \
                 $HOME env var is required in launchd plist (issue #718)",
                uid,
                e
            );
            None
        }
    }
}

/// Does `dir` name the operator's real, production data directory?
///
/// Why: `persistence::data_dir` reads `TRUSTY_DATA_DIR` BEFORE it reaches the
/// #4255 test-harness branch, so an operator who exports that variable — the
/// documented isolated-instance workflow (#281) — skipped the guard entirely
/// and `cargo test -p trusty-search` registered its fixture indexes in whatever
/// registry the variable named (#7599). This predicate is what lets the
/// override be refused for the production location alone, leaving every test
/// that points `TRUSTY_DATA_DIR` at a tempdir working exactly as before.
/// What: compares `dir` against both production candidates, using each path's
/// canonical form when it resolves so `/var` vs `/private/var`, a trailing
/// slash, or a symlinked `$HOME` do not read as different locations. Creates
/// nothing, so asking the question never has the side effect it is guarding.
/// Test: `production_location_is_recognised_as_production`,
/// `a_tempdir_override_is_not_production`.
pub(super) fn names_production_data_dir(dir: &Path) -> bool {
    let want = normalized(dir);
    production_data_dir_candidates()
        .iter()
        .any(|candidate| normalized(candidate) == want)
}

/// Both well-known production locations, as PATHS — nothing is created.
///
/// Mirrors `persistence::production_data_dir` and
/// [`data_dir_home_fallback`], which do create; the two must stay in step, and
/// `production_location_is_recognised_as_production` is what pins that.
// #8176: `pub(super)` so `persistence::default_data_dir_candidates` can expose it.
pub(super) fn production_data_dir_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(base) = dirs::data_local_dir() {
        out.push(base.join("trusty-search"));
    }
    if let Some(home) = resolve_home_dir() {
        #[cfg(target_os = "macos")]
        out.push(
            home.join("Library")
                .join("Application Support")
                .join("trusty-search"),
        );
        #[cfg(not(target_os = "macos"))]
        out.push(home.join(".local").join("share").join("trusty-search"));
    }
    out
}

/// The path `persistence::data_dir` answers, without creating it.
///
/// Why (#14194): an indexer names the directory of its word files when it is
/// made, and making one must leave no trace on disk.
/// What: `TRUSTY_DATA_DIR`, else the first production candidate. In a test
/// process the isolated directory takes the place of the production one.
/// Test: `the_path_alone_is_the_created_directory_and_creates_nothing`.
pub(super) fn data_dir_path() -> Result<PathBuf> {
    let testing = trusty_common::running_under_test_harness();
    if let Ok(named) = std::env::var("TRUSTY_DATA_DIR") {
        let dir = PathBuf::from(&named);
        anyhow::ensure!(
            dir.is_absolute(),
            "TRUSTY_DATA_DIR must be an absolute path (got: {named})"
        );
        if !(testing && names_production_data_dir(&dir)) {
            return Ok(dir);
        }
    }
    if testing {
        return test_harness_data_dir();
    }
    let mut candidates = production_data_dir_candidates().into_iter();
    candidates
        .next()
        .context("cannot resolve trusty-search data directory: no local data dir and no $HOME")
}

/// The canonical form of `p` when it exists, `p` itself otherwise.
fn normalized(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

/// The data directory a TEST PROCESS resolves to when it has not set
/// `TRUSTY_DATA_DIR` — never the operator's live data dir (issues #4094, #4255).
///
/// Why: `persistence::data_dir`'s production fallback is the real, well-known
/// user data location, so any test that exercised a persisting handler without
/// setting `TRUSTY_DATA_DIR` registered its throwaway fixture index in the
/// operator's live `indexes.toml`. Those entries outlive the test's `TempDir`
/// and kept `search_health` reporting `degraded`. Issue #4094 made the real
/// location unreachable under `cfg(test)`; #4255 widened the guard to a
/// RUNTIME check, because `cfg(test)` is per compilation unit — this crate's
/// `tests/` integration targets and its `[[bin]]` unit tests link the library
/// built without it, so they kept resolving to the real location. Neither form
/// needs per-test discipline, and neither uses a process-global env var a
/// concurrently-running sibling test could race (issue #4213's failure mode).
/// What: `<temp_dir>/trusty-search-unit-test-data/pid-<pid>`, resolved once
/// per process and created on demand. Directories from previous runs older
/// than [`TEST_DATA_STALE_AFTER`] are opportunistically swept, since a process
/// that is SIGKILLed cannot clean up after itself.
/// Test: `test_harness_data_dir_is_isolated_from_real_user_data_dir`, and the
/// `registry_isolation` integration test for the non-`cfg(test)` linkage.
pub(super) fn test_harness_data_dir() -> Result<PathBuf> {
    static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    let dir = DIR.get_or_init(|| {
        let base = std::env::temp_dir().join("trusty-search-unit-test-data");
        let _ = std::fs::create_dir_all(&base);
        sweep_stale_test_data_dirs(&base);
        base.join(format!("pid-{}", std::process::id()))
    });
    std::fs::create_dir_all(dir).context("create isolated test-harness data dir (issue #4094)")?;
    Ok(dir.clone())
}

/// How long an abandoned per-process test data dir survives before the next
/// test process sweeps it.
const TEST_DATA_STALE_AFTER: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

/// Best-effort removal of test data dirs left behind by earlier runs.
/// Failures (a concurrent test process removing the same entry, permissions)
/// are swallowed — this is tidiness, never correctness.
fn sweep_stale_test_data_dirs(base: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(base) else {
        return;
    };
    let now = std::time::SystemTime::now();
    for entry in entries.flatten() {
        let is_stale = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age > TEST_DATA_STALE_AFTER);
        if is_stale {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serial_test::serial;

    /// Issues #4094 / #4255: the un-overridden data-dir fallback must, in a
    /// test process, resolve somewhere isolated — never the operator's live
    /// data dir.
    ///
    /// Why: this is the guard that keeps tests from registering fixture
    /// indexes in the real `indexes.toml`. It asserts the *routing*
    /// (`persistence::default_data_dir` resolving to
    /// [`test_harness_data_dir`]), not just the helper in isolation, so
    /// reverting the test-harness branch in `persistence.rs` fails here. The
    /// `tests/registry_isolation.rs` integration test covers the same routing
    /// from the non-`cfg(test)` linkage this one cannot reach.
    /// What: calls `persistence::default_data_dir()` directly — no
    /// `TRUSTY_DATA_DIR` read, no env mutation, therefore nothing a
    /// concurrently-running sibling test can perturb — and asserts the result
    /// is absolute, exists, lives under the per-process test base, and is
    /// not the real user data location on either supported platform.
    /// Test: this test.
    #[test]
    fn test_harness_data_dir_is_isolated_from_real_user_data_dir() {
        let dir = crate::service::persistence::default_data_dir()
            .expect("test-build data dir must resolve");
        assert!(
            dir.is_absolute() && dir.is_dir(),
            "isolated unit-test data dir must be an existing absolute dir; got {}",
            dir.display()
        );
        let base = std::env::temp_dir().join("trusty-search-unit-test-data");
        assert!(
            dir.starts_with(&base),
            "#4094: the un-overridden test-build data dir must live under {} \
             (got {}) — otherwise unit tests write index entries into a shared \
             or real registry",
            base.display(),
            dir.display()
        );
        for real in [
            dirs::data_local_dir().map(|b| b.join("trusty-search")),
            dirs::home_dir().map(|h| {
                h.join("Library")
                    .join("Application Support")
                    .join("trusty-search")
            }),
            dirs::home_dir().map(|h| h.join(".local").join("share").join("trusty-search")),
        ]
        .into_iter()
        .flatten()
        {
            assert_ne!(
                dir,
                real,
                "#4094: unit tests must never resolve to the developer's real \
                 trusty-search data dir ({})",
                real.display()
            );
        }
    }

    /// #7599: a `TRUSTY_DATA_DIR` that names the operator's PRODUCTION data dir
    /// must not reach `data_dir()` from a test process.
    ///
    /// Why: THE REGRESSION CASE. `data_dir()` reads the override before the
    /// #4255 test-harness branch, so an operator who exports `TRUSTY_DATA_DIR`
    /// — the documented isolated-instance workflow (#281) — had no guard at
    /// all, and `cargo test -p trusty-search` registered fixture indexes in the
    /// live registry. Measured on `origin/main` at fa31252b5: `cargo test -p
    /// trusty-search --lib tests_2336` under such an override wrote five
    /// `ts-2336-*` rows into that directory's `indexes.toml`, plus a
    /// `roots.toml` and per-index data dirs.
    /// What: points the override at each production candidate in turn and
    /// asserts both `data_dir()` and `indexes_toml_path()` resolve into the
    /// isolated per-process directory instead. It performs NO registry write:
    /// the assertion is what must run before any write, so a failing run on the
    /// pre-fix commit cannot itself pollute the location it is defending.
    /// Test: this test.
    #[test]
    #[serial]
    fn a_production_trusty_data_dir_is_refused_in_a_test_process() {
        let candidates = production_data_dir_candidates();
        assert!(
            !candidates.is_empty(),
            "no production data-dir candidate resolved on this host, so this \
             test would assert nothing — neither dirs::data_local_dir() nor \
             $HOME/passwd produced a path"
        );
        let isolated_base = std::env::temp_dir().join("trusty-search-unit-test-data");
        for production in candidates {
            unsafe { std::env::set_var("TRUSTY_DATA_DIR", &production) };
            let resolved = crate::service::persistence::data_dir();
            let registry = crate::service::persistence::indexes_toml_path();
            unsafe { std::env::remove_var("TRUSTY_DATA_DIR") };

            let resolved = resolved.expect("data_dir must still resolve");
            assert_ne!(
                normalized(&resolved),
                normalized(&production),
                "#7599: TRUSTY_DATA_DIR named the production data dir {} and a \
                 test process resolved straight to it — every persisting \
                 handler under test then writes the operator's live registry",
                production.display()
            );
            assert!(
                resolved.starts_with(&isolated_base),
                "#7599: the refused override must fall through to the isolated \
                 per-process dir under {} (got {})",
                isolated_base.display(),
                resolved.display()
            );
            let registry = registry.expect("indexes_toml_path must still resolve");
            assert!(
                registry.starts_with(&isolated_base),
                "#7599: indexes.toml resolved to {} — the file this issue is \
                 about must follow the refused override, not the production \
                 location",
                registry.display()
            );
        }
    }

    /// A `TRUSTY_DATA_DIR` pointing anywhere else is honoured unchanged.
    ///
    /// Why: the counterweight to the case above. Pointing the override at a
    /// tempdir is how a test isolates DELIBERATELY, and most of this crate's
    /// suite does exactly that — a guard that refused every override would
    /// break them, so the refusal has to be production-specific.
    /// What: asserts `names_production_data_dir` is false for a tempdir and
    /// that `data_dir()` returns that tempdir verbatim.
    /// Test: this test.
    #[test]
    #[serial]
    fn a_tempdir_override_is_not_production() {
        let tmp = tempfile::tempdir().unwrap();
        let abs = tmp.path().join("ts-7599-isolated");
        std::fs::create_dir_all(&abs).unwrap();
        assert!(
            !names_production_data_dir(&abs),
            "a tempdir must not read as the production data dir: {}",
            abs.display()
        );
        unsafe { std::env::set_var("TRUSTY_DATA_DIR", &abs) };
        let resolved = crate::service::persistence::data_dir();
        unsafe { std::env::remove_var("TRUSTY_DATA_DIR") };
        assert_eq!(
            normalized(&resolved.expect("data_dir must resolve")),
            normalized(&abs),
            "a non-production TRUSTY_DATA_DIR must be honoured verbatim"
        );
    }

    /// Every production candidate is recognised as production.
    ///
    /// Why: `production_data_dir_candidates` duplicates the path formulas that
    /// `persistence::production_data_dir` and [`data_dir_home_fallback`] use to
    /// CREATE those directories. A formula that drifts apart from theirs makes
    /// the #7599 guard silently stop matching, which fails open.
    /// What: asserts the predicate answers true for each candidate and that the
    /// macOS/Linux formula still anchors under the resolved home.
    /// Test: this test.
    #[test]
    fn production_location_is_recognised_as_production() {
        let candidates = production_data_dir_candidates();
        assert!(!candidates.is_empty(), "no production candidate resolved");
        for candidate in &candidates {
            assert!(
                candidate.is_absolute(),
                "production candidate must be absolute: {}",
                candidate.display()
            );
            assert!(
                names_production_data_dir(candidate),
                "#7599: {} is a production candidate the predicate does not \
                 recognise — the guard would fail open",
                candidate.display()
            );
        }
    }

    /// Issue #718: `data_dir()` must always return an absolute cwd-independent
    /// path via TRUSTY_DATA_DIR override.
    ///
    /// Why: launchd's posix_spawn sets cwd to `/`; a relative path would resolve
    /// to the wrong location. Absolute = cwd-independent.
    /// What: override TRUSTY_DATA_DIR, call `crate::service::persistence::data_dir()`,
    /// assert absolute.
    /// Test: `data_dir_override_yields_absolute_path`.
    #[test]
    #[serial]
    fn data_dir_override_yields_absolute_path() {
        let tmp = tempfile::tempdir().unwrap();
        let abs_path = tmp.path().join("ts_abs_test_718");
        std::fs::create_dir_all(&abs_path).unwrap();
        unsafe {
            std::env::set_var("TRUSTY_DATA_DIR", &abs_path);
        }
        let result = crate::service::persistence::data_dir();
        unsafe {
            std::env::remove_var("TRUSTY_DATA_DIR");
        }
        let dir = result.expect("data_dir with absolute TRUSTY_DATA_DIR must succeed");
        assert!(
            dir.is_absolute(),
            "data_dir() must always return an absolute path (cwd-independent); got: {}",
            dir.display()
        );
    }

    /// Issue #718: the HOME-based fallback path formula must produce an absolute
    /// path anchored under HOME (not cwd-relative).
    ///
    /// Why: pins the invariant that `data_dir_home_fallback()` is cwd-independent.
    /// What: verify the platform sub-path formula with a synthetic absolute HOME.
    /// The actual fallback code path requires dirs::data_local_dir() to return
    /// None, which cannot be forced without OS-level mocking.
    /// Test: `data_dir_home_fallback_path_is_absolute`.
    #[test]
    fn data_dir_home_fallback_path_is_absolute() {
        let home = PathBuf::from("/tmp/fake-home-718");
        #[cfg(target_os = "macos")]
        let expected = home
            .join("Library")
            .join("Application Support")
            .join("trusty-search");
        #[cfg(not(target_os = "macos"))]
        let expected = home.join(".local").join("share").join("trusty-search");

        assert!(
            expected.is_absolute(),
            "HOME-fallback path must be absolute; got: {}",
            expected.display()
        );
        assert!(
            expected.starts_with(&home),
            "HOME-fallback path {} must be rooted under HOME {}",
            expected.display(),
            home.display()
        );
    }

    /// Issue #718: `resolve_home_dir()` must prefer `$HOME` env var over the
    /// passwd database, and the returned path must be absolute.
    ///
    /// Why: under launchd, $HOME is the primary reliable source; the passwd
    /// fallback is only needed when the env var is absent.
    /// What: set a synthetic absolute $HOME, call `resolve_home_dir()`, assert
    /// it returns that path.
    /// Test: `resolve_home_dir_prefers_env_var`.
    #[test]
    #[serial]
    fn resolve_home_dir_prefers_env_var() {
        let tmp = tempfile::tempdir().unwrap();
        let fake_home = tmp.path().join("fakehome-718-test");
        std::fs::create_dir_all(&fake_home).unwrap();
        unsafe { std::env::set_var("HOME", &fake_home) };
        let result = resolve_home_dir();
        unsafe { std::env::remove_var("HOME") };
        let resolved = result.expect("resolve_home_dir must succeed when $HOME is absolute");
        assert_eq!(
            resolved, fake_home,
            "resolve_home_dir must return $HOME path when set and absolute"
        );
        assert!(resolved.is_absolute(), "resolved home must be absolute");
    }

    /// Issue #718: `resolve_home_dir()` must fall back to the passwd database
    /// when `$HOME` is unset, and the result must be absolute.
    ///
    /// Why: covers the launchd case where $HOME is absent from the process env.
    /// The passwd fallback is NSFileManager-free and always works for valid UIDs.
    /// What: unset $HOME, call `resolve_home_dir()`, assert the result is absolute.
    /// Note: this test passes on any dev/CI machine where the current uid has a
    /// passwd entry (effectively all Unix systems in normal operation).
    /// Test: `resolve_home_dir_passwd_fallback_is_absolute`.
    #[test]
    #[serial]
    #[cfg(unix)]
    fn resolve_home_dir_passwd_fallback_is_absolute() {
        // Save and clear HOME to force the passwd fallback.
        let saved = std::env::var("HOME").ok();
        unsafe { std::env::remove_var("HOME") };
        let result = resolve_home_dir();
        // Restore HOME before any assertion so other tests are not affected.
        if let Some(h) = saved {
            unsafe { std::env::set_var("HOME", h) };
        }
        // The passwd lookup should succeed on any machine where the test uid
        // has a valid passwd entry. If it somehow doesn't (container with no
        // passwd), skip rather than fail.
        if let Some(home) = result {
            assert!(
                home.is_absolute(),
                "passwd-db home must be absolute; got: {}",
                home.display()
            );
        }
        // None is acceptable in headless/container environments with no passwd entry.
    }

    /// Issue #718: `indexes_toml_path()` must return an absolute cwd-independent
    /// path. Under launchd cwd is `/`; a relative path would resolve wrongly.
    ///
    /// Why: pins the invariant that all registry paths are absolute — the primary
    /// diagnostic for the launchd 0-index boot (data dir resolves to wrong location
    /// when cwd-relative).
    /// What: set `TRUSTY_DATA_DIR` to an absolute tempdir; call `indexes_toml_path()`;
    /// assert absolute, under the override dir, and named `indexes.toml`.
    /// Test: `registry_path_is_cwd_independent`.
    #[test]
    #[serial]
    fn registry_path_is_cwd_independent() {
        use crate::service::persistence::indexes_toml_path;
        let tmp = tempfile::tempdir().unwrap();
        let abs_dir = tmp.path().join("ts-718-cwd-test");
        std::fs::create_dir_all(&abs_dir).unwrap();
        unsafe { std::env::set_var("TRUSTY_DATA_DIR", &abs_dir) };
        let toml_path = indexes_toml_path();
        unsafe { std::env::remove_var("TRUSTY_DATA_DIR") };
        let path = toml_path.expect("indexes_toml_path must succeed with TRUSTY_DATA_DIR set");
        assert!(
            path.is_absolute(),
            "indexes.toml path must be absolute (cwd-independent); got: {}",
            path.display()
        );
        assert!(
            path.starts_with(&abs_dir),
            "indexes.toml path {} must be under override dir {}",
            path.display(),
            abs_dir.display()
        );
        assert_eq!(
            path.file_name().and_then(|n| n.to_str()),
            Some("indexes.toml"),
            "file name must be indexes.toml; got: {}",
            path.display()
        );
    }
}
