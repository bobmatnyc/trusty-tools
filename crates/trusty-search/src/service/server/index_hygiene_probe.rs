//! The freshness probe of one index (#10534), split from `index_hygiene`.
//!
//! Why: a probe stats files and runs git, so one hung or huge root must not
//! hold a blocking thread for long, and an error must never read `fresh`.
//! What: [`freshness`] judges one [`Member`] within [`Bounds`]: a deadline of
//! [`PROBE_DEADLINE`] and at most [`MAX_PROBE_ENTRIES`] walked entries or
//! changed paths per index. A bound hit, a walk error, an unreadable file or
//! any git failure reads `unknown`.
//! Test: `index_hygiene_10534_tests`.

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant, UNIX_EPOCH};

use crate::service::reconcile::should_skip_for_reconcile;
use crate::service::walker::rel_path_in_skipped_dir;

use super::{Freshness, Member, Presence};

/// Wall-clock budget for one index's probe; past it the index reads
/// `unknown`. Each git call is also bounded by `trusty_common::git::PROBE_TIMEOUT`.
pub(in crate::service::server) const PROBE_DEADLINE: Duration = Duration::from_secs(10);

/// Most directory entries (or changed paths) one probe visits before it reads
/// `unknown`; bounds the walk of a huge non-git root.
pub(in crate::service::server) const MAX_PROBE_ENTRIES: usize = 50_000;

/// The limits one probe runs under.
#[derive(Debug, Clone, Copy)]
pub(in crate::service::server) struct Bounds {
    /// Past this instant the probe answers `unknown`.
    pub deadline: Instant,
    /// Entries left to visit before the probe answers `unknown`.
    pub max_entries: usize,
}

impl Bounds {
    /// [`PROBE_DEADLINE`] from now and [`MAX_PROBE_ENTRIES`].
    pub(in crate::service::server) fn standard() -> Self {
        Self {
            deadline: Instant::now() + PROBE_DEADLINE,
            max_entries: MAX_PROBE_ENTRIES,
        }
    }

    /// Spend one entry; `false` once the deadline or the entry budget is gone.
    fn spend(&mut self) -> bool {
        if self.max_entries == 0 || Instant::now() >= self.deadline {
            return false;
        }
        self.max_entries -= 1;
        true
    }
}

/// How current one index is, under [`Bounds::standard`]. Blocking.
///
/// Why: design brief section 4 and the PM ruling on open question 5: head SHA
/// plus newest mtime against `last_indexed`, no content digest. A failed
/// probe is `unknown`, never `fresh`.
/// What: missing root → `root_missing`; unjudged root → `unknown`; no stamp →
/// `never_indexed`; unreadable root → `unknown`. A root at or under a `.git`
/// entry: `behind` when the indexed HEAD (in memory, else persisted) differs
/// from HEAD, HEAD's commit time is after the stamp, or a changed or untracked
/// path under the root is newer than it. Any other root: `behind` when the
/// bounded walk finds a newer file. A git failure, a walk or `stat` error, or
/// a bound hit → `unknown`. A `fresh` answer for a resident index with no
/// active watcher reads `unwatched` (design brief section 4: `fresh` needs a
/// live watcher or a parked index).
/// Test: `freshness_is_fresh_when_nothing_changed_since_the_index`,
/// `freshness_is_behind_when_a_file_is_newer_than_the_index`,
/// `freshness_is_behind_when_head_moved_past_the_indexed_sha`,
/// `freshness_is_never_indexed_without_a_stamp`,
/// `freshness_is_root_missing_for_a_missing_root`,
/// `freshness_is_unknown_for_an_unjudged_root`,
/// `freshness_is_unknown_for_an_unreadable_root`,
/// `freshness_is_unknown_when_git_errors`,
/// `freshness_is_unwatched_for_a_resident_index_with_no_watcher`,
/// `freshness_is_unknown_when_a_probe_bound_is_hit`,
/// `freshness_is_unknown_for_an_unreadable_subdirectory`,
/// `freshness_is_unknown_when_only_git_status_fails`.
pub(in crate::service::server) fn freshness(m: &Member, git_bin: &str) -> Freshness {
    freshness_with(m, git_bin, Bounds::standard())
}

/// [`freshness`] under explicit `bounds`.
pub(in crate::service::server) fn freshness_with(
    m: &Member,
    git_bin: &str,
    bounds: Bounds,
) -> Freshness {
    match probe(m, git_bin, bounds) {
        Freshness::Fresh if m.unwatched => Freshness::Unwatched,
        other => other,
    }
}

/// [`freshness_with`] before the watcher rule.
fn probe(m: &Member, git_bin: &str, mut bounds: Bounds) -> Freshness {
    match m.presence {
        Presence::Missing => return Freshness::RootMissing,
        Presence::Unknown => return Freshness::Unknown,
        Presence::Present => {}
    }
    let Some(last) = m.last_indexed_unix.filter(|&t| t > 0) else {
        return Freshness::NeverIndexed;
    };
    let root = &m.candidate.root_path;
    if std::fs::read_dir(root).is_err() {
        return Freshness::Unknown;
    }
    let top = root
        .ancestors()
        .find(|a| std::fs::symlink_metadata(a.join(".git")).is_ok());
    let changed = match top {
        Some(top) => git_changed(root, top, last, m, git_bin, &mut bounds),
        None => newer_in_tree(root, last, &mut bounds),
    };
    match changed {
        Some(true) => Freshness::Behind,
        Some(false) => Freshness::Fresh,
        None => Freshness::Unknown,
    }
}

/// Has the git root changed since `last`? `None` on any failure or bound hit.
fn git_changed(
    root: &Path,
    top: &Path,
    last: u64,
    m: &Member,
    git_bin: &str,
    bounds: &mut Bounds,
) -> Option<bool> {
    let (head, committed) = head_commit(root, git_bin)?;
    let moved = m.indexed_head_sha.as_deref().is_some_and(|h| h != head);
    if moved || committed > last {
        return Some(true);
    }
    dirty_since(root, top, last, git_bin, bounds)
}

/// HEAD's sha and committer time, or `None` on any git failure.
fn head_commit(root: &Path, git_bin: &str) -> Option<(String, u64)> {
    let out = run_git(root, git_bin, &["log", "-1", "--format=%H %ct"])?;
    let text = std::str::from_utf8(&out).ok()?.trim().to_string();
    let (sha, time) = text.split_once(' ')?;
    Some((sha.to_string(), time.parse().ok()?))
}

/// Is a changed or untracked path under `root` newer than `last`?
///
/// What: `git status --porcelain -z -- .` from `root`; paths are relative to
/// `top`. A path the reconcile walk skips (`.trusty-search`, `target`, …) is
/// ignored; an untracked directory is walked; a deleted path reads its nearest
/// existing ancestor's mtime. `None` on a git failure, an unreadable path or
/// a bound hit.
fn dirty_since(
    root: &Path,
    top: &Path,
    last: u64,
    git_bin: &str,
    bounds: &mut Bounds,
) -> Option<bool> {
    let args = [
        "--no-optional-locks",
        "status",
        "--porcelain",
        "-z",
        "--untracked-files=normal",
        "--",
        ".",
    ];
    let out = run_git(root, git_bin, &args)?;
    let mut entries = out.split(|b| *b == 0);
    while let Some(entry) = entries.next() {
        if entry.len() < 4 {
            continue;
        }
        if !bounds.spend() {
            return None;
        }
        if matches!(entry[0], b'R' | b'C') {
            entries.next();
        }
        let rel = String::from_utf8_lossy(&entry[3..]);
        let path = top.join(rel.trim_end_matches('/'));
        let Ok(under_root) = path.strip_prefix(root) else {
            continue;
        };
        if should_skip_for_reconcile(under_root) {
            continue;
        }
        let changed = if rel.ends_with('/') {
            newer_in_tree(&path, last, bounds)?
        } else {
            path_changed_since(&path, last)?
        };
        if changed {
            return Some(true);
        }
    }
    Some(false)
}

/// Was the file at `path` changed after `last`? A deleted path reads its
/// nearest existing ancestor's mtime. `None` when it cannot be read.
fn path_changed_since(path: &Path, last: u64) -> Option<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => Some(mtime_unix(&meta)? > last),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let meta = path
                .ancestors()
                .skip(1)
                .find_map(|a| std::fs::metadata(a).ok())?;
            Some(mtime_unix(&meta)? > last)
        }
        Err(_) => None,
    }
}

/// Does the tree under `dir` hold a file newer than `last`?
///
/// Why: the reconcile walk skips unreadable subtrees and reads a failed
/// `stat` as mtime 0, so it can answer "nothing newer" for a tree it could
/// not read. This walk fails closed instead; reconcile keeps its own.
/// What: prunes the reconcile skip set by root-relative path, stops at the
/// first newer file (`Some(true)`), and answers `None` on any walk or
/// metadata error or a bound hit.
/// Test: `freshness_is_unknown_for_an_unreadable_subdirectory`,
/// `freshness_is_unknown_when_a_probe_bound_is_hit`.
fn newer_in_tree(dir: &Path, last: u64, bounds: &mut Bounds) -> Option<bool> {
    let walk = walkdir::WalkDir::new(dir)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            let Ok(rel) = e.path().strip_prefix(dir) else {
                return false;
            };
            if e.file_type().is_dir() {
                !rel_path_in_skipped_dir(rel, &[])
            } else {
                !should_skip_for_reconcile(rel)
            }
        });
    for entry in walk {
        if !bounds.spend() {
            return None;
        }
        let entry = entry.ok()?;
        if !entry.file_type().is_file() {
            continue;
        }
        let meta = entry.metadata().ok()?;
        if mtime_unix(&meta)? > last {
            return Some(true);
        }
    }
    Some(false)
}

/// A file's mtime as unix seconds.
fn mtime_unix(meta: &std::fs::Metadata) -> Option<u64> {
    let modified = meta.modified().ok()?;
    modified
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
}

/// Run `git_bin args` in `root`, bounded; stdout on success, else `None`.
fn run_git(root: &Path, git_bin: &str, args: &[&str]) -> Option<Vec<u8>> {
    let mut cmd = Command::new(git_bin);
    cmd.args(args).current_dir(root);
    match trusty_common::git::output_bounded(cmd, trusty_common::git::PROBE_TIMEOUT) {
        Ok(out) if out.status.success() => Some(out.stdout),
        Ok(out) => {
            tracing::debug!(
                root = %root.display(),
                "index hygiene: git {args:?} failed: {} (#10534)",
                String::from_utf8_lossy(&out.stderr).trim()
            );
            None
        }
        Err(e) => {
            tracing::debug!(root = %root.display(), "index hygiene: git {args:?}: {e} (#10534)");
            None
        }
    }
}
