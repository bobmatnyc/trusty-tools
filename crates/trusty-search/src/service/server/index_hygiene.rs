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

use serde::Serialize;

use crate::service::orphan_report::{classify_root, RootState};
use crate::service::persistence::PersistedIndex;
use crate::service::project_resolve::{
    classify_root_kind, f7_order, gather_candidates, Candidate, RootKind,
};

use super::state::SearchAppState;

#[path = "index_hygiene_probe.rs"]
mod probe;
pub(super) use probe::freshness;
#[cfg(test)]
pub(super) use probe::{freshness_with, Bounds};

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

/// [`report_with`] with the production git: the entry point the
/// `?details=true` list and `index_status` call.
/// Test: `freshness_and_duplicate_class_reproduce_the_live_table_10534`.
pub(super) async fn report(state: &SearchAppState, only: Option<&str>) -> HashMap<String, Hygiene> {
    report_with(state, only, GIT).await
}

/// Freshness and duplicate class for every listed index, or only `only`.
///
/// Why: the one probe the `?details=true` list and `index_status` share, so
/// both report the same values; the git program is injectable so a test can
/// force git to fail.
/// What: reads `indexes.toml` (a warn and the cold store alone when it cannot
/// be read), the cold store and the resident handles, then classifies every
/// row on the blocking pool. Freshness is probed, and an entry answered, for
/// `only`, else for every resident and cold-store id — the rows `GET /indexes`
/// lists. A failed task answers an empty map, which callers render as
/// [`Hygiene::UNKNOWN`].
/// Test: `freshness_and_duplicate_class_reproduce_the_live_table_10534`.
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
        // #10534: each read guard drops at its own `;`, before the next await.
        let stamp = handle.last_indexed_at.read().await.clone();
        let indexed_head_sha = handle.indexed_head_sha.read().await.clone();
        let watching = state.watcher_manager.is_watching(&handle.id).await;
        resident.push(Resident {
            id: handle.id.0.clone(),
            root: handle.root_path.clone(),
            indexed_head_sha,
            last_indexed_unix: stamp.as_deref().and_then(rfc3339_unix),
            watching,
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
                // #10534: a parked row has no in-memory SHA; use the persisted one.
                indexed_head_sha: live
                    .and_then(|r| r.indexed_head_sha.clone())
                    .or_else(|| row.and_then(|r| r.indexed_head_sha.clone())),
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

/// An RFC 3339 stamp as unix seconds; `None` when it does not parse.
fn rfc3339_unix(stamp: &str) -> Option<u64> {
    let parsed = chrono::DateTime::parse_from_rfc3339(stamp).ok()?;
    u64::try_from(parsed.timestamp()).ok()
}
