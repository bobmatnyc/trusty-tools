//! Build provenance the console reports on `GET /health` (#13064).
//!
//! Why: a running console could name its crate version but not the commit
//! that built it, so a stale install could not be told from the merged one
//! without a restart log.
//! What: the compile-time values `build.rs` stamps through
//! `build_provenance.rs`; each is `"unknown"` when the package has no git
//! repository of its own.
//! Test: `health_reports_commit_without_an_origin_header_13064` in
//! `server/tests.rs`; the stamping rules in `tests/build_provenance.rs`.

/// Short git SHA of the build, or `"unknown"`.
pub const GIT_HASH: &str = env!("GIT_COMMIT_HASH");

/// Full 40-character git SHA of the build, or `"unknown"`.
pub const GIT_HASH_FULL: &str = env!("GIT_COMMIT_HASH_FULL");

/// `"1"` when the build tree had uncommitted or untracked changes, else `"0"`.
pub const GIT_DIRTY: &str = env!("GIT_DIRTY");

/// True when the build tree was dirty, so [`GIT_HASH`] describes it only in part.
pub fn is_dirty() -> bool {
    GIT_DIRTY == "1"
}
