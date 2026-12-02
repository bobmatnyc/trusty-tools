//! `dashboard_build.py`'s refresh layer: the gh refresh pool behind the Build view.
//!
//! Why: [`super::build_json`] takes the fetched repo rows and the fetch meta
//! as inputs; this module produces them as the frozen script does (#12471 a).
//! What: [`RefreshPool::fetch_all`] serves the cached rows at once and
//! refreshes expired repos on a worker pool (TTLs, rate-limit backoff, the
//! GraphQL budget, the persisted `build-repos.json`); [`RefreshPool::live_repos`]
//! and [`discover_repos`] name the repos; [`build_with_refresh`] joins the
//! pool to `build_json`. gh, tmux, git and the clock are injected
//! ([`GhRunner`], a run closure, [`crate::Clock`]); the cache directory comes
//! from the caller and has no default.
//! Departures: a persisted row or gh reply of a shape the script would raise
//! on mid-request (a non-number fetch time, a non-list run page) reads as
//! stale or empty; the error text of a raising shape is Python's for the
//! shapes the goldens cover (`KeyError('number')`, `AttributeError` on a
//! `str`), else the same class with a best-effort message; a boolean in
//! `gql_calls` or `rate_until` reads as 1 or 0; a refresh that panics is
//! recorded as that repo's error, as a raise is. A failed cache write is kept
//! in [`PersistStatus`] (the script only logs it).
//! Test: `refresh_matches_python_goldens`, and the error arms in
//! `tests/build_refresh.rs`.
// #12471: item a, the refresh layer port.

mod fetch;
mod gh;
mod persist;
mod pool;
mod repos;

#[cfg(test)]
mod tests;

use std::path::Path;

pub use gh::{GhCall, GhOutcome, GhRunner, SystemGh, rate_reset_at};
pub use pool::{FetchAll, FetchOne, FetchOpts, Fetched, PersistStatus, RefreshPool};
pub use repos::{CmdOut, discover_repos, system_run};

use super::cancel::GhDirs;
use super::{BuildError, BuildRig};

/// Most repos a discovery or live listing returns.
pub const MAX_REPOS: usize = 120;
/// Seconds a repo's rows stay fresh while one of its runs is unfinished.
pub const CACHE_S: f64 = 60.0;
/// Seconds a repo's rows stay fresh once every run has finished.
pub const CACHE_DONE_S: f64 = 300.0;
/// Refresh workers.
pub const POOL: usize = 12;
/// Seconds between PR, job and release reads of a repo outside the priority list.
pub const PR_TTL_S: f64 = 3600.0;
/// The same for a priority repo.
pub const PRIORITY_PR_TTL_S: f64 = 600.0;
/// GraphQL calls allowed in any rolling hour.
pub const GQL_HOUR_MAX: usize = 300;
/// GraphQL calls allowed in one refresh run.
pub const GQL_RUN_MAX: usize = 40;
/// The most GraphQL calls one repo's fetch can make.
pub const GQL_REPO_CALLS: usize = 10;
/// gh subcommands that go over GraphQL.
pub const GQL_CMDS: [&str; 4] = ["pr", "release", "issue", "project"];
/// Backoff when a rate-limit error names no reset time.
pub const RATE_FALLBACK_S: f64 = 3600.0;
/// The persisted file's shape version.
pub const SCHEMA: i64 = 2;
/// Seconds a live repo listing is reused.
pub const LIVE_TTL: f64 = 60.0;
/// Runs kept per repo across refreshes.
pub const KEEP_RUNS: usize = 200;
/// Job lookups per repo per refresh.
pub const MAX_JOBS: usize = 10;
/// The bound on one gh call, seconds.
pub const GH_TIMEOUT_S: u64 = 40;
/// The persisted cache's file name inside the caller's cache directory.
pub const CACHE_FILE: &str = "build-repos.json";
/// The `gh run list` fields.
pub const RUN_FIELDS: &str = "databaseId,displayTitle,status,conclusion,headBranch,headSha,event,createdAt,startedAt,updatedAt,url,workflowName";
/// The `gh pr list` fields.
pub const PR_FIELDS: &str = "number,title,body,headRefName,headRefOid,url,state,isDraft,createdAt,updatedAt,mergedAt,closedAt,author,reviewDecision,latestReviews,mergeStateStatus,mergeCommit,statusCheckRollup";

/// The rig names the refresh layer reads; the script hard-codes them. See #12277.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefreshRig {
    /// Repos always fetched first, with the shorter PR TTL (`PRIORITY`).
    pub priority: Vec<String>,
    /// The gh config directory per owner (`GH_DUETTO`, `GH_BOB`).
    pub gh_dirs: GhDirs,
}

/// `build(now, days, repos, ..., fetch=None, cache_dir=...)`: the Build view
/// answer with its rows and meta from [`RefreshPool::fetch_all`].
///
/// Why: the seam `build_json` leaves open; the server calls this.
/// What: `input` is `build_json`'s input; its `rows` and `meta` are replaced
/// by the pool's answer for `repos` (the cache read from `cache_dir`).
/// Test: `build_with_refresh_feeds_rows_and_meta_to_build_json`.
///
/// # Errors
/// [`BuildError`] when `input` is not a JSON object, or as `build_json`.
pub fn build_with_refresh(
    input: &str,
    rig: &BuildRig,
    pool: &RefreshPool,
    repos: &[String],
    cache_dir: Option<&Path>,
) -> Result<String, BuildError> {
    use crate::pyjson_load::PyValue;
    let v = crate::pyjson_load::loads(input).map_err(|e| BuildError::Json(e.py_str()))?;
    let PyValue::Dict(mut pairs) = v else {
        return Err(BuildError::Field("input"));
    };
    let got = pool.fetch_all(
        repos,
        FetchOpts {
            cache_dir: cache_dir.map(Path::to_path_buf),
            ..FetchOpts::default()
        },
    );
    pairs.retain(|(k, _)| k != "rows" && k != "meta");
    pairs.push(("rows".to_owned(), got.rows.clone()));
    pairs.push(("meta".to_owned(), got.meta.clone()));
    let text = crate::pyval::dumps(&PyValue::Dict(pairs), None, false);
    super::build_json(&text, rig)
}
