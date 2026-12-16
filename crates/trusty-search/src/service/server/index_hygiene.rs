//! Per-index freshness and duplicate class (#10534).
//!
//! Why: `list_indexes` marked neither a stale index nor a duplicate one, so an
//! operator (and tm's doctor) could not tell a day-old corpus or a worktree
//! twin from the live index of a project. Design brief section 4, items 1
//! and 2 of #10534.
//! What: [`report`] reads the persisted registry rows and the resident handles
//! (no corpus load, no project map), probes each root with one `stat` and, for
//! freshness, git, and answers `freshness` plus `duplicate_class` per index id.
//! [`duplicate_classes`] is the pure classifier; [`freshness`] is the probe for
//! one index. Every probe failure reads `unknown`, never `fresh`.
//! Test: `index_hygiene_10534_tests`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::UNIX_EPOCH;

use serde::Serialize;

use crate::service::orphan_report::{classify_root, RootState};
use crate::service::persistence::PersistedIndex;
use crate::service::project_resolve::{
    classify_root_kind, f7_order, gather_candidates, Candidate, RootKind,
};
use crate::service::reconcile::{collect_stale_files_by_mtime, should_skip_for_reconcile};

use super::state::SearchAppState;

/// How many threads probe freshness at once in one request.
const PROBE_WORKERS: usize = 8;

/// The git program production probes spawn.
const GIT: &str = "git";

/// How current an index's corpus is against its root.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Freshness {
    /// Nothing under the root changed after the last index.
    Fresh,
    /// Resident, root present, no active watcher, and nothing changed yet.
    Unwatched,
    /// HEAD moved, a commit or a working-tree file is newer than the index.
    Behind,
    /// The index was never built (no `last_indexed` stamp).
    NeverIndexed,
    /// The root is gone and its parent survives it.
    RootMissing,
    /// A probe failed or the root could not be judged.
    Unknown,
}

/// Why an index is not its group's live index (design brief section 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DuplicateClass {
    /// The root is a git worktree.
    Worktree,
    /// The root is missing.
    Orphan,
    /// Another index has the same root and wins ruling f7.
    SameRoot,
    /// The root nests with another index's root and loses to it.
    NestedRoot,
    /// Another root has the same `content:` identity and wins ruling f7.
    ContentTwin,
}

/// Whether the root is on disk, as `orphan_report::classify_root` judges it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Presence {
    Present,
    Missing,
    Unknown,
}

/// The two fields one index row carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Hygiene {
    pub freshness: Freshness,
    /// `None`: the winner, or a root that could not be judged.
    pub duplicate_class: Option<DuplicateClass>,
}

impl Hygiene {
    /// The answer for an id the classifier did not see.
    pub(crate) const UNKNOWN: Self = Self {
        freshness: Freshness::Unknown,
        duplicate_class: None,
    };
}

/// What a resident handle adds to its persisted row.
#[derive(Debug, Clone)]
pub(super) struct Resident {
    pub id: String,
    pub root: PathBuf,
    /// The HEAD the handle was indexed at; in memory only.
    pub indexed_head_sha: Option<String>,
    /// The handle's in-memory `last_indexed_at`, as unix seconds.
    pub last_indexed_unix: Option<u64>,
    /// A live file watcher runs for the index.
    pub watching: bool,
}

/// The facts one index is judged on.
#[derive(Debug, Clone)]
pub(super) struct Member {
    /// Kind probed; `reindexed_unix` holds `last_indexed_unix` so ruling f7
    /// ranks recency without opening a corpus.
    pub candidate: Candidate,
    pub presence: Presence,
    /// The later of the persisted and in-memory stamps; `None` when unset or 0.
    pub last_indexed_unix: Option<u64>,
    pub indexed_head_sha: Option<String>,
    /// Resident with no active watcher (#10534 `unwatched`).
    pub unwatched: bool,
}

/// Freshness and duplicate class for every listed index, or only `only`.
///
/// Why: the one entry point the `?details=true` list and `index_status` share,
/// so both report the same values.
/// What: reads `indexes.toml` (a warn and the cold store alone when it cannot
/// be read), the cold store and the resident handles, then classifies every
/// row on the blocking pool. Freshness is probed, and an entry answered, for
/// `only`, else for every resident and cold-store id — the rows `GET /indexes`
/// lists. A failed task answers an empty map, which callers render as
/// [`Hygiene::UNKNOWN`].
/// Test: `freshness_and_duplicate_class_reproduce_the_live_table_10534`.
pub(super) async fn report(state: &SearchAppState, only: Option<&str>) -> HashMap<String, Hygiene> {
    report_with(state, only, GIT).await
}

/// [`report`] with an injectable git program, so a test can force git to fail.
pub(super) async fn report_with(
    state: &SearchAppState,
    only: Option<&str>,
    git_bin: &'static str,
) -> HashMap<String, Hygiene> {
    let mut persisted = match crate::service::project_map_state::MapContext::capture(state) {
        Ok(ctx) => ctx.persisted,
        Err(e) => {
            tracing::warn!(
                "index hygiene: registry unreadable, using the cold store: {e} (#10534)"
            );
            Vec::new()
        }
    };
    for cold in state.cold_store.snapshot() {
        if !persisted.iter().any(|p| p.id == cold.id) {
            persisted.push(cold);
        }
    }
    let mut probe_ids: Vec<String> = match only {
        Some(id) => vec![id.to_string()],
        None => state
            .cold_store
            .snapshot()
            .into_iter()
            .map(|e| e.id)
            .collect(),
    };
    let mut resident = Vec::new();
    for handle in state.registry.list_handles() {
        if only.is_none() {
            probe_ids.push(handle.id.0.clone());
        }
        let stamp = handle.last_indexed_at.read().await.clone();
        resident.push(Resident {
            id: handle.id.0.clone(),
            root: handle.root_path.clone(),
            indexed_head_sha: handle.indexed_head_sha.read().await.clone(),
            last_indexed_unix: stamp.as_deref().and_then(rfc3339_unix),
            watching: state.watcher_manager.is_watching(&handle.id).await,
        });
    }
    let task = tokio::task::spawn_blocking(move || {
        classify_rows(&persisted, &resident, &probe_ids, git_bin)
    });
    task.await.unwrap_or_else(|e| {
        tracing::error!("index hygiene: classify task failed: {e} (#10534)");
        HashMap::new()
    })
}

/// Add `freshness` and `duplicate_class` to each parked `GET /indexes` row.
pub(super) fn annotate(
    mut rows: Vec<serde_json::Value>,
    hygiene: &HashMap<String, Hygiene>,
) -> Vec<serde_json::Value> {
    for row in &mut rows {
        let h = row["id"]
            .as_str()
            .and_then(|id| hygiene.get(id))
            .copied()
            .unwrap_or(Hygiene::UNKNOWN);
        row["freshness"] = serde_json::json!(h.freshness);
        row["duplicate_class"] = serde_json::json!(h.duplicate_class);
    }
    rows
}

/// Classify every row; probe freshness for, and answer, the `probe_ids` rows.
///
/// What: one candidate per persisted row plus each unpersisted resident
/// handle (`gather_candidates`), kinds probed with `classify_root_kind`,
/// presence with `classify_root`. Blocking.
/// Test: `freshness_and_duplicate_class_reproduce_the_live_table_10534`.
pub(super) fn classify_rows(
    persisted: &[PersistedIndex],
    resident: &[Resident],
    probe_ids: &[String],
    git_bin: &str,
) -> HashMap<String, Hygiene> {
    let names = crate::service::constants::ephemeral_dir_names();
    let pairs: Vec<(String, PathBuf)> = resident
        .iter()
        .map(|r| (r.id.clone(), r.root.clone()))
        .collect();
    let members: Vec<Member> = gather_candidates(persisted, &pairs)
        .into_iter()
        .map(|mut c| {
            let row = persisted.iter().find(|p| p.id == c.index_id);
            let live = resident.iter().find(|r| r.id == c.index_id);
            let last = [
                row.and_then(|r| r.last_indexed_unix),
                live.and_then(|r| r.last_indexed_unix),
            ]
            .into_iter()
            .flatten()
            .filter(|&t| t > 0)
            .max();
            c.kind = classify_root_kind(&c.root_path, &names);
            c.reindexed_unix = last;
            Member {
                presence: presence(&c.root_path),
                last_indexed_unix: last,
                indexed_head_sha: live.and_then(|r| r.indexed_head_sha.clone()),
                unwatched: live.is_some_and(|r| !r.watching),
                candidate: c,
            }
        })
        .collect();
    let classes = duplicate_classes(&members);
    let probe: Vec<&Member> = members
        .iter()
        .filter(|m| probe_ids.contains(&m.candidate.index_id))
        .collect();
    let fresh = freshness_all(&probe, git_bin);
    probe
        .iter()
        .zip(fresh)
        .map(|(m, value)| {
            let id = m.candidate.index_id.clone();
            let hygiene = Hygiene {
                freshness: value,
                duplicate_class: classes.get(&id).copied(),
            };
            (id, hygiene)
        })
        .collect()
}

/// The duplicate class of every member that is not a winner.
///
/// Why: design brief section 4 — classes in order worktree, orphan,
/// same_root, nested_root, content_twin; the winner rule is ruling f7
/// unchanged ([`f7_order`]: main checkout, else most recent).
/// What: a `Worktree` kind → `worktree`; a missing root → `orphan`. Among the
/// rest whose kind can win: an index that is not the f7 best of the indexes
/// sharing its root → `same_root`; one whose root strictly nests with
/// another's and loses → `nested_root` (the worse kind loses; equal kinds,
/// the inner root loses); one that is not the f7 best of the roots sharing its
/// `content:` identity → `content_twin`. Roots compare lexically: stored roots
/// are canonical, and a `/Volumes` root is never `stat`ed.
/// Test: `freshness_and_duplicate_class_reproduce_the_live_table_10534`,
/// `same_root_pair_keeps_the_f7_winner_10534`.
pub(super) fn duplicate_classes(members: &[Member]) -> HashMap<String, DuplicateClass> {
    let mut out = HashMap::new();
    for m in members {
        let id = m.candidate.index_id.clone();
        if m.candidate.kind == RootKind::Worktree {
            out.insert(id, DuplicateClass::Worktree);
        } else if m.presence == Presence::Missing {
            out.insert(id, DuplicateClass::Orphan);
        }
    }
    let live: Vec<&Member> = members
        .iter()
        .filter(|m| !out.contains_key(&m.candidate.index_id) && m.candidate.kind.can_win())
        .collect();
    for m in &live {
        let c = &m.candidate;
        let class = if !is_best(c, &live, |o| o.root_path == c.root_path) {
            Some(DuplicateClass::SameRoot)
        } else if live.iter().any(|o| loses_nesting(c, &o.candidate)) {
            Some(DuplicateClass::NestedRoot)
        } else if content_identity(c).is_some()
            && !is_best(c, &live, |o| content_identity(o) == content_identity(c))
        {
            Some(DuplicateClass::ContentTwin)
        } else {
            None
        };
        if let Some(class) = class {
            out.insert(c.index_id.clone(), class);
        }
    }
    out
}

/// Is `c` the f7 best of the live members `peer` selects (itself included)?
fn is_best(c: &Candidate, live: &[&Member], peer: impl Fn(&Candidate) -> bool) -> bool {
    live.iter()
        .map(|m| &m.candidate)
        .filter(|o| peer(*o))
        .min_by(|a, b| f7_order(a, b))
        .is_none_or(|best| best.index_id == c.index_id)
}

/// Does `c` lose a strict nesting with `o`?
fn loses_nesting(c: &Candidate, o: &Candidate) -> bool {
    if c.root_path == o.root_path {
        return false;
    }
    if c.root_path.starts_with(&o.root_path) {
        c.kind >= o.kind
    } else if o.root_path.starts_with(&c.root_path) {
        o.kind < c.kind
    } else {
        false
    }
}

/// The stored identity when it is a `content:<sha>` one.
fn content_identity(c: &Candidate) -> Option<&str> {
    c.repo_identity
        .as_deref()
        .filter(|id| id.starts_with("content:"))
}

/// Presence of `root`; `/Volumes` is never `stat`ed.
fn presence(root: &Path) -> Presence {
    match classify_root(root) {
        RootState::Present => Presence::Present,
        RootState::Orphaned => Presence::Missing,
        RootState::Indeterminate(_) => Presence::Unknown,
    }
}

/// [`freshness`] for each member, on at most [`PROBE_WORKERS`] threads, in order.
fn freshness_all(members: &[&Member], git_bin: &str) -> Vec<Freshness> {
    if members.is_empty() {
        return Vec::new();
    }
    let chunks: Vec<&[&Member]> = members
        .chunks(members.len().div_ceil(PROBE_WORKERS))
        .collect();
    std::thread::scope(|s| {
        let joins: Vec<_> = chunks
            .iter()
            .map(|chunk| {
                let chunk = *chunk;
                s.spawn(move || {
                    chunk
                        .iter()
                        .map(|m| freshness(m, git_bin))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        joins
            .into_iter()
            .zip(&chunks)
            .flat_map(|(join, chunk)| {
                join.join()
                    .unwrap_or_else(|_| vec![Freshness::Unknown; chunk.len()])
            })
            .collect()
    })
}

/// How current one index is. Blocking.
///
/// Why: design brief section 4 and the PM ruling on open question 5: head SHA
/// plus newest mtime against `last_indexed`, no content digest. A failed
/// probe is `unknown`, never `fresh`.
/// What: missing root → `root_missing`; unjudged root → `unknown`; no stamp →
/// `never_indexed`; unreadable root → `unknown`. A root at or under a `.git`
/// entry: `behind` when the in-memory indexed HEAD differs from HEAD, HEAD's
/// commit time is after the stamp, or a changed or untracked path under the
/// root is newer than it; any git failure → `unknown`. Any other root:
/// `behind` when the reconcile mtime walk finds a newer file. A `fresh`
/// answer for a resident index with no active watcher reads `unwatched`
/// (design brief section 4: `fresh` needs a live watcher or a parked index).
/// Test: `freshness_is_fresh_when_nothing_changed_since_the_index`,
/// `freshness_is_behind_when_a_file_is_newer_than_the_index`,
/// `freshness_is_behind_when_head_moved_past_the_indexed_sha`,
/// `freshness_is_never_indexed_without_a_stamp`,
/// `freshness_is_root_missing_for_a_missing_root`,
/// `freshness_is_unknown_for_an_unjudged_root`,
/// `freshness_is_unknown_for_an_unreadable_root`,
/// `freshness_is_unknown_when_git_errors`,
/// `freshness_is_unwatched_for_a_resident_index_with_no_watcher`.
pub(super) fn freshness(m: &Member, git_bin: &str) -> Freshness {
    match probe_freshness(m, git_bin) {
        Freshness::Fresh if m.unwatched => Freshness::Unwatched,
        other => other,
    }
}

/// [`freshness`] before the watcher rule.
fn probe_freshness(m: &Member, git_bin: &str) -> Freshness {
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
    match top {
        Some(top) => git_freshness(root, top, last, m.indexed_head_sha.as_deref(), git_bin),
        None if collect_stale_files_by_mtime(root, last).is_empty() => Freshness::Fresh,
        None => Freshness::Behind,
    }
}

/// [`freshness`] for a root inside a git work tree whose top is `top`.
fn git_freshness(
    root: &Path,
    top: &Path,
    last: u64,
    indexed_head: Option<&str>,
    git_bin: &str,
) -> Freshness {
    let Some((head, committed)) = head_commit(root, git_bin) else {
        return Freshness::Unknown;
    };
    if indexed_head.is_some_and(|h| h != head) || committed > last {
        return Freshness::Behind;
    }
    match dirty_since(root, top, last, git_bin) {
        Some(true) => Freshness::Behind,
        Some(false) => Freshness::Fresh,
        None => Freshness::Unknown,
    }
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
/// existing ancestor's mtime. `None` on a git failure or an unreadable path.
fn dirty_since(root: &Path, top: &Path, last: u64, git_bin: &str) -> Option<bool> {
    let out = run_git(
        root,
        git_bin,
        &[
            "--no-optional-locks",
            "status",
            "--porcelain",
            "-z",
            "--untracked-files=normal",
            "--",
            ".",
        ],
    )?;
    let mut entries = out.split(|b| *b == 0);
    while let Some(entry) = entries.next() {
        if entry.len() < 4 {
            continue;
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
        if changed_since(&path, rel.ends_with('/'), last)? {
            return Some(true);
        }
    }
    Some(false)
}

/// Was `path` changed after `last`? `None` when it cannot be read.
fn changed_since(path: &Path, is_dir: bool, last: u64) -> Option<bool> {
    if is_dir {
        return Some(!collect_stale_files_by_mtime(path, last).is_empty());
    }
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

/// An RFC 3339 stamp as unix seconds; `None` when it does not parse.
fn rfc3339_unix(stamp: &str) -> Option<u64> {
    let parsed = chrono::DateTime::parse_from_rfc3339(stamp).ok()?;
    u64::try_from(parsed.timestamp()).ok()
}
