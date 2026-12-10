//! Which cloud-only files of an opted-in root the hydrate phase downloads.
//!
//! Why (#13170): the walk lists every dataless file; only those the walker
//! would admit (extension, size caps, the index's own filters) may be
//! downloaded, and a file already indexed that the provider later evicted
//! must not be downloaded again while it is unchanged. The corpus keeps a
//! content hash per file but no mtime or size, so this module keeps the
//! minimum it needs: a `cloud_hydrate.json` beside the corpus mapping each
//! indexed file of the root to its (mtime, size) when it was walked.
//! What: [`hydrate_root`] selects the candidates and runs [`hydrate`]; a
//! dataless file is a candidate unless the index holds it AND its (mtime,
//! size) equals the recorded one. [`update_record`] rewrites the record after
//! the post-download walk. Off macOS nothing is downloaded.
//! Test: `unchanged_evicted_file_is_not_downloaded_again`,
//! `non_opted_root_downloads_nothing`, `opted_root_downloads_and_indexes`.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::hydrate::{
    hydrate_until, Candidate, FetchFn, FreeSpaceFn, HydrateLimits, HydrateOutcome,
};
use crate::core::registry::IndexHandle;
use crate::service::walker::WalkResult;

/// The record's file name, next to the index's corpus.
const RECORD_FILE: &str = "cloud_hydrate.json";

/// A file's modification time and size when the walk last saw it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct FileStamp {
    mtime_secs: i64,
    mtime_nanos: i64,
    size: u64,
}

impl FileStamp {
    fn of(meta: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            mtime_secs: meta.mtime(),
            mtime_nanos: meta.mtime_nsec(),
            size: meta.len(),
        }
    }
}

/// Corpus key → stamp for every file of an opted-in root.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct HydrateRecord {
    #[serde(default)]
    files: BTreeMap<String, FileStamp>,
}

/// The hydrate phase's result for one root.
#[derive(Debug, Default)]
pub(super) struct RootHydrate {
    /// The phase ran (macOS, candidates selected); else the walk's
    /// `cloud_only` count stands.
    pub(super) ran: bool,
    pub(super) outcome: HydrateOutcome,
    /// Dataless files over a size cap: (files, bytes); never downloaded.
    pub(super) over_cap: (u64, u64),
    /// Dataless files outside the allowlisted root (an additional root):
    /// (files, bytes); never downloaded, still reported as `cloud_only`.
    pub(super) other_roots: (u64, u64),
    /// Where the record lives and what it held, for [`update_record`].
    pub(super) record: Option<(PathBuf, HydrateRecord)>,
}

#[cfg(test)]
pub(super) type TestHooks = (FetchFn, FreeSpaceFn, HydrateLimits);

#[cfg(test)]
static TEST_HOOKS: std::sync::Mutex<Vec<(PathBuf, TestHooks)>> = std::sync::Mutex::new(Vec::new());

/// Test seam: hydrate `root` with these hooks instead of the real download.
#[cfg(test)]
pub(super) fn set_test_hooks(root: &Path, hooks: TestHooks) {
    let mut all = TEST_HOOKS.lock().unwrap_or_else(|p| p.into_inner());
    all.retain(|(r, _)| r != root);
    all.push((root.to_path_buf(), hooks));
}

#[cfg(test)]
fn test_hooks(root: &Path) -> Option<TestHooks> {
    let all = TEST_HOOKS.lock().unwrap_or_else(|p| p.into_inner());
    all.iter().find(|(r, _)| r == root).map(|(_, h)| h.clone())
}

#[cfg(not(test))]
fn test_hooks(_root: &Path) -> Option<(FetchFn, FreeSpaceFn, HydrateLimits)> {
    None
}

fn canonical_root(handle: &IndexHandle) -> PathBuf {
    std::fs::canonicalize(&handle.root_path).unwrap_or_else(|_| handle.root_path.clone())
}

fn key_for(handle: &IndexHandle, root: &Path, path: &Path) -> String {
    crate::core::index_roots::relative_path(root, &handle.additional_roots, path)
}

/// Download the candidates among `walk.cloud_only` within `budget` bytes.
///
/// What: see the module doc. Candidate selection stats each dataless file on
/// the blocking pool under a deadline (a stat never downloads); a failure
/// there downloads nothing this run. `budget` is what the root's local files
/// leave; the bytes of its evicted indexed files are taken off it too.
/// Test: `second_unchanged_reindex_downloads_nothing`,
/// `unchanged_evicted_file_is_not_downloaded_again`,
/// `opted_root_downloads_and_indexes`.
pub(super) async fn hydrate_root(
    handle: &std::sync::Arc<IndexHandle>,
    walk: &WalkResult,
    budget: u64,
) -> RootHydrate {
    let root = canonical_root(handle);
    let hooks = test_hooks(&root);
    let mut limits = hooks
        .as_ref()
        .map_or_else(HydrateLimits::production, |(_, _, l)| l.clone());
    limits.cancel = Some(super::semaphore::index_cancel_flag(&handle.id));
    // #13170: candidate selection counts against the phase deadline.
    let phase_end = tokio::time::Instant::now() + limits.phase;
    if !cfg!(target_os = "macos") && hooks.is_none() {
        return RootHydrate::default();
    }
    let (record_path, indexed) = {
        let indexer = handle.indexer.read().await;
        let path = indexer
            .corpus_store()
            .and_then(|c| c.path().parent().map(|d| d.join(RECORD_FILE)));
        let indexed: HashSet<String> = match indexer.indexed_file_set().await {
            Ok(keys) => keys.into_iter().collect(),
            Err(e) => {
                tracing::warn!("hydrate[{}]: indexed-file read failed ({e:#})", handle.id);
                HashSet::new()
            }
        };
        (path, indexed)
    };
    let (h, cloud, rp) = (
        std::sync::Arc::clone(handle),
        walk.cloud_only.clone(),
        record_path.clone(),
    );
    let selected = crate::core::bounded_io::run_bounded(
        move || {
            let record = rp.as_deref().map(load_record).unwrap_or_default();
            let (cands, skipped) = select(&h, &cloud, &indexed, &record);
            (cands, skipped, record)
        },
        Some(Duration::from_secs(300)),
    )
    .await;
    let Ok((
        candidates,
        Skipped {
            over_cap,
            other_roots,
            evicted,
        },
        record,
    )) = selected
    else {
        tracing::warn!(
            "hydrate[{}]: candidate selection did not finish (#13170)",
            handle.id
        );
        return RootHydrate::default();
    };
    let (fetch, free) = match hooks {
        Some((fetch, free, _)) => (fetch, free),
        None => (
            super::hydrate::production_fetch(),
            super::hydrate::production_free_space(),
        ),
    };
    // #13170: an evicted file still counts against the budget; eviction
    // never frees room for another download.
    let budget = budget.saturating_sub(evicted.1);
    let outcome = hydrate_until(phase_end, &root, candidates, budget, &limits, fetch, free).await;
    if !outcome.downloaded.is_empty() {
        tracing::info!(
            "hydrate[{}]: downloaded {} cloud-only file(s), {} bytes (#13170)",
            handle.id,
            outcome.downloaded.len(),
            outcome.downloaded_bytes
        );
    }
    RootHydrate {
        ran: true,
        outcome,
        over_cap,
        other_roots,
        record: record_path.map(|p| (p, record)),
    }
}

/// Dataless files [`select`] set aside: (files, bytes) per reason.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Skipped {
    pub(super) over_cap: (u64, u64),
    pub(super) other_roots: (u64, u64),
    /// Indexed files the provider evicted, unchanged since the record.
    pub(super) evicted: (u64, u64),
}

fn tally(slot: &mut (u64, u64), len: u64) {
    *slot = (slot.0 + 1, slot.1.saturating_add(len));
}

/// Split `cloud` into download candidates and the files set aside.
///
/// What: only files under the canonical primary root, and under none of the
/// index's additional roots, are candidates (#13170: the opt-in names one
/// exact root). Over-cap files and indexed files unchanged since the record
/// are not candidates either; the latter are tallied as `evicted`, whose
/// bytes the caller keeps counted against the budget.
/// Test: `additional_root_file_is_not_downloaded`,
/// `unchanged_evicted_file_is_not_downloaded_again`,
/// `second_unchanged_reindex_downloads_nothing`.
pub(super) fn select(
    handle: &IndexHandle,
    cloud: &[(PathBuf, u64)],
    indexed: &HashSet<String>,
    record: &HydrateRecord,
) -> (Vec<Candidate>, Skipped) {
    let opts = crate::service::index_admission::walk_options(handle);
    let root = canonical_root(handle);
    let extra: Vec<PathBuf> = handle
        .additional_roots
        .iter()
        .map(|r| std::fs::canonicalize(r).unwrap_or_else(|_| r.clone()))
        .collect();
    let (mut cands, mut skipped) = (Vec::new(), Skipped::default());
    for (path, len) in cloud {
        // #13170: the download opt-in covers the exact allowlisted root only.
        if !path.starts_with(&root) || extra.iter().any(|r| path.starts_with(r)) {
            tally(&mut skipped.other_roots, *len);
            continue;
        }
        if crate::service::walker::len_exceeds_caps(path, *len, &opts) {
            tally(&mut skipped.over_cap, *len);
            continue;
        }
        let key = key_for(handle, &root, path);
        let unchanged = std::fs::metadata(path)
            .map(|m| record.files.get(&key) == Some(&FileStamp::of(&m)))
            .unwrap_or(false);
        // #13170: an indexed file the provider evicted keeps its chunks.
        if unchanged && indexed.contains(&key) {
            tally(&mut skipped.evicted, *len);
            continue;
        }
        cands.push(Candidate {
            path: path.clone(),
            size: *len,
        });
    }
    (cands, skipped)
}

pub(super) fn load_record(path: &Path) -> HydrateRecord {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
            tracing::warn!(
                "hydrate: unreadable {} ({e}); starting afresh",
                path.display()
            );
            HydrateRecord::default()
        }),
        Err(_) => HydrateRecord::default(),
    }
}

/// Rewrite the record from the post-download walk.
///
/// What: stamps every admitted local file, and keeps the old stamp of each
/// dataless file still on record (an evicted file stays indexed). Files gone
/// from the walk drop out. Blocking; a failed write logs and keeps the old
/// record, which at worst downloads an evicted file again.
/// Test: `unchanged_evicted_file_is_not_downloaded_again`.
pub(super) fn update_record(
    handle: &IndexHandle,
    record_path: &Path,
    old: &HydrateRecord,
    walk: &WalkResult,
) {
    let root = canonical_root(handle);
    let mut files = BTreeMap::new();
    for path in &walk.files {
        if let Ok(meta) = std::fs::metadata(path) {
            files.insert(key_for(handle, &root, path), FileStamp::of(&meta));
        }
    }
    for (path, _) in &walk.cloud_only {
        let key = key_for(handle, &root, path);
        if let Some(stamp) = old.files.get(&key) {
            files.insert(key, *stamp);
        }
    }
    let record = HydrateRecord { files };
    let tmp = record_path.with_extension("json.tmp");
    let written = serde_json::to_vec(&record)
        .map_err(std::io::Error::other)
        .and_then(|bytes| std::fs::write(&tmp, bytes))
        .and_then(|()| std::fs::rename(&tmp, record_path));
    if let Err(e) = written {
        tracing::warn!("hydrate[{}]: could not save {RECORD_FILE} ({e})", handle.id);
    }
}
