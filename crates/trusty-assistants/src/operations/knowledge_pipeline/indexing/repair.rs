//! Correct a stale `include_paths` on an own index, and report an empty one
//! (#13766).
//!
//! Why: an older `ta` registered its indexes with `include_paths: ["notes"]`.
//! A folder with no `notes/` then indexes nothing, and nothing said so.
//! What: [`stale_include`] finds exactly that value. The caller writes the
//! pending mark ([`mark`]) BEFORE it clears the value, because afterwards the
//! config no longer shows that the index was never filled. [`resume`] asks
//! for one reindex, never a forced one (#13768), and [`finish`] removes the
//! mark only once a walk begun after the correction has ended with the index
//! filled. [`correct_all`] runs all of it for a daemon start (`super::at_start`).
//! [`empty_reason`] says why a ready index with 0 chunks is not healthy.
//! Test: `super::repair_tests`.

use super::{OKG_EXCLUDE_GLOBS, at_start, call};
use crate::knowledge::{ProtectedStore, persistence};
use crate::runner::log::{self, InstanceLog};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use trusty_common::search_rpc;

/// The pending mark, under the OKG's bookkeeping tree, which no index admits.
/// `walk_before` is the index's last walk when the reindex was accepted; it is
/// absent until then.
const MARK: &str = "_state/search-reindex-pending.json";

/// Status reads in a row that may fail while a reindex is waited for.
const MISSES: u32 = 12;

/// One instance's own index and the log its lines go to.
pub(super) struct Own {
    pub(super) store: ProtectedStore,
    pub(super) log: Arc<InstanceLog>,
}

/// A reindex may still run, and search no longer says whether it does.
#[derive(Debug, thiserror::Error)]
#[error("the end of the reindex could not be seen: {0:#}")]
struct Unseen(anyhow::Error);

/// Whether `config` carries exactly the list an older `ta` wrote.
///
/// What: any other non-empty list is somebody else's; it is logged and kept.
/// Test: `any_other_include_paths_value_is_kept`.
pub(super) fn stale_include(store: &ProtectedStore, config: &Value) -> bool {
    let include = included(config);
    if include == ["notes"] {
        return true;
    }
    if !include.is_empty() {
        tracing::warn!(index_id = %store.index_id, include_paths = ?include,
            "document index keeps include_paths that `ta` did not write");
    }
    false
}

/// The strings of `config`'s `key` list; empty when it has none.
fn strings<'a>(config: &'a Value, key: &str) -> Vec<&'a str> {
    let list = config.get(key).and_then(Value::as_array);
    list.into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

fn included(config: &Value) -> Vec<&str> {
    strings(config, "include_paths")
}

/// The index's own root, resolved: the mark's writer refuses symlinks.
fn mark_path(root: &Path) -> anyhow::Result<PathBuf> {
    Ok(root.canonicalize()?.join(MARK))
}

/// Record that the index still has to be filled.
pub(super) async fn mark(store: &ProtectedStore) -> anyhow::Result<()> {
    save(store, json!({})).await
}

async fn save(store: &ProtectedStore, mark: Value) -> anyhow::Result<()> {
    let root = store.root.clone();
    tokio::task::spawn_blocking(move || {
        let path = mark_path(&root)?;
        if let Some(parent) = path.parent() {
            persistence::private_dir(parent)?;
        }
        persistence::write_bytes(&path, mark.to_string().as_bytes())?;
        Ok(())
    })
    .await?
}

/// The pending mark, if any.
async fn pending(store: &ProtectedStore) -> anyhow::Result<Option<Value>> {
    let root = store.root.clone();
    tokio::task::spawn_blocking(move || Ok(persistence::read(&mark_path(&root)?)?)).await?
}

async fn clear(store: &ProtectedStore) -> anyhow::Result<()> {
    match tokio::fs::remove_file(mark_path(&store.root)?).await {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

fn state(status: &Value) -> Option<&str> {
    status
        .get("status")
        .or_else(|| status.get("index_status"))
        .and_then(Value::as_str)
}

fn building(status: &Value) -> bool {
    state(status) == Some("indexing")
}

fn chunks(status: &Value) -> Option<u64> {
    status.get("chunk_count").and_then(Value::as_u64)
}

/// Ask for the reindex a pending mark owes; `true` when one was accepted.
///
/// Why: the request can fail, or the process can stop, after the config was
/// corrected; the mark then brings a later start or bind back here.
/// What: nothing without a mark. Unless `corrected` just now, nothing while
/// the index is building, and an index already filled only loses its mark.
/// The mark gains `walk_before` after the daemon accepted the request: it
/// accepts one reindex per index, so every later walk is a corrected one.
/// Test: `an_interrupted_correction_is_filled_by_a_later_start`.
pub(super) async fn resume(
    socket: &Path,
    store: &ProtectedStore,
    corrected: bool,
) -> anyhow::Result<bool> {
    if pending(store).await?.is_none() {
        return Ok(false);
    }
    let before = super::index_status(socket, store).await?;
    if !corrected && (building(&before) || finish(socket, store, &before).await?) {
        return Ok(false);
    }
    mark(store).await?;
    // #13768: never `force`; a forced walk that finds no file empties an index.
    // `background` queues it behind every other background reindex.
    call(
        socket,
        search_rpc::METHOD_INDEX_REINDEX,
        json!({"index_id":store.index_id,"body":{"force":false,"background":true}}),
    )
    .await
    .map_err(|e| {
        // A lost reply is not a refusal: the daemon may have accepted.
        if e.downcast_ref::<search_rpc::SearchRpcError>().is_some() {
            e
        } else {
            Unseen(e).into()
        }
    })?;
    save(
        store,
        json!({"walk_before": before.get("last_walk_started_at")}),
    )
    .await?;
    Ok(true)
}

/// Remove the mark when `status` shows the index filled; whether it did.
///
/// What: an index with chunks is filled once a walk other than `walk_before`
/// ended with no error. One with none is filled when its folder has no file
/// to admit.
/// Test: `start_clears_the_legacy_include_paths_and_a_second_start_is_quiet`,
/// `an_empty_folder_is_corrected_once_and_not_reported`.
async fn finish(socket: &Path, store: &ProtectedStore, status: &Value) -> anyhow::Result<bool> {
    let Some(mark) = pending(store).await? else {
        return Ok(true);
    };
    let absent = |key: &str| status.get(key).is_none_or(Value::is_null);
    let filled = match chunks(status) {
        Some(0) => !admits_a_file(socket, store).await?,
        Some(_) => {
            let walk = status.get("last_walk_started_at").filter(|w| w.is_string());
            state(status) == Some("ready")
                && absent("last_walk_error")
                && absent("promotion_deferred")
                && mark
                    .get("walk_before")
                    .is_some_and(|before| walk.is_some_and(|walk| walk != before))
        }
        None => false,
    };
    if filled {
        clear(store).await?;
    }
    Ok(filled)
}

/// The index's status once no reindex is running or queued for it.
///
/// What: search reports `indexing` from the accepted request to the end of
/// the reindex, failed or not, so the wait has no time limit. It gives up
/// after [`MISSES`] unanswered reads in a row.
/// Test: `an_unseen_end_stops_the_remaining_corrections`.
async fn settled(socket: &Path, store: &ProtectedStore, every: Duration) -> anyhow::Result<Value> {
    let mut missed = 0;
    loop {
        match super::index_status(socket, store).await {
            Ok(status) if !building(&status) => return Ok(status),
            Ok(_) => missed = 0,
            Err(e) => {
                missed += 1;
                if missed >= MISSES {
                    return Err(e);
                }
            }
        }
        tokio::time::sleep(every).await;
    }
}

/// Correct and fill the indexes of `owns` that need it, smallest document
/// folder first, one at a time.
///
/// Why: one instance has about 14,600 documents; the small ones would wait
/// behind it.
/// What: nothing is measured when no index needs it. A folder that cannot be
/// measured goes last. The next reindex is requested only after the previous
/// one ended or failed; when that end cannot be seen, the rest is left to the
/// next start. Every failure is logged.
/// Test: `a_start_corrects_the_smallest_folder_first_one_at_a_time`,
/// `an_unseen_end_stops_the_remaining_corrections`.
pub(super) async fn correct_all(socket: &Path, owns: Vec<Own>, every: Duration) {
    let mut due = Vec::new();
    for own in owns {
        match log::scope(Arc::clone(&own.log), needs_work(socket, &own.store)).await {
            Ok(true) => due.push(own),
            Ok(false) => {}
            Err(e) => {
                log::scope(Arc::clone(&own.log), async {
                    at_start::report(&own.store, &Err(e));
                })
                .await;
            }
        }
    }
    let mut sized = Vec::new();
    for own in due {
        sized.push((markdown_bytes(&own.store.root).await, own));
    }
    sized.sort_by_key(|(bytes, _)| bytes.unwrap_or(u64::MAX));
    let mut stopped = false;
    for (_, Own { store, log }) in sized {
        let seen = log::scope(log, async {
            if stopped {
                tracing::warn!(index_id = %store.index_id,
                    "document index: not corrected, next try at the next start");
                return true;
            }
            let result = check_at_start(socket, &store, every).await;
            at_start::report(&store, &result);
            !result.is_err_and(|e| e.is::<Unseen>())
        })
        .await;
        stopped |= !seen;
    }
}

/// Whether the index has the legacy list or a reindex still owed; reads only.
async fn needs_work(socket: &Path, store: &ProtectedStore) -> anyhow::Result<bool> {
    if !super::registered(socket, store).await? {
        return Ok(false);
    }
    Ok(stale_include(store, &super::config(socket, store).await?)
        || pending(store).await?.is_some())
}

/// The bytes of the Markdown files under `root` from their directory entries,
/// opening none; `None` when a part of the folder cannot be read.
async fn markdown_bytes(root: &Path) -> Option<u64> {
    let root = root.to_path_buf();
    let sum = move || {
        let mut bytes = 0;
        let walk = walkdir::WalkDir::new(&root).into_iter();
        for entry in walk.filter_entry(|e| !bookkeeping(e.file_name())) {
            let entry = entry.ok()?;
            if entry.file_type().is_file() && entry.path().extension().is_some_and(|x| x == "md") {
                bytes += entry.metadata().ok()?.len();
            }
        }
        Some(bytes)
    };
    tokio::task::spawn_blocking(sum).await.ok().flatten()
}

/// Whether `name` is one of the OKG's bookkeeping trees.
fn bookkeeping(name: &std::ffi::OsStr) -> bool {
    OKG_EXCLUDE_GLOBS
        .iter()
        .any(|glob| name == glob.trim_end_matches("/**"))
}

/// Correct, fill and check the own index at a daemon start; never creates it.
///
/// Why: the confirmed bind was the only place that corrected an index, and an
/// instance set up long ago never binds again.
/// What: an unregistered index is reported and left alone, a foreign root is
/// an error before any write. A running reindex is waited out first, since it
/// may walk with the old list. Returns the same status value as `super::at`.
/// Test: `start_clears_the_legacy_include_paths_and_a_second_start_is_quiet`,
/// `start_changes_nothing_on_a_foreign_root`,
/// `start_never_creates_an_unregistered_index`,
/// `a_failed_config_write_asks_for_no_reindex_and_is_retried`.
pub(super) async fn check_at_start(
    socket: &Path,
    store: &ProtectedStore,
    every: Duration,
) -> anyhow::Result<Value> {
    if !super::registered(socket, store).await? {
        return Ok(super::unregistered(store));
    }
    settled(socket, store, every).await?;
    let corrected = stale_include(store, &super::config(socket, store).await?);
    if corrected {
        mark(store).await?;
        super::set_config(socket, store, json!({"include_paths": []})).await?;
        tracing::info!(index_id = %store.index_id, "cleared the legacy include_paths");
    }
    if resume(socket, store, corrected).await? {
        let status = settled(socket, store, every).await.map_err(Unseen)?;
        finish(socket, store, &status).await?;
    }
    super::verdict(socket, store).await
}

/// Why a ready index must not read as connected; `None` when it may.
///
/// What: only an index with 0 chunks and no walk under way is looked at. It
/// is reported when its folder holds a file it would admit, and, in other
/// words, when the folder cannot be read.
/// Test: `an_empty_index_over_documents_is_not_connected_and_says_why`,
/// `an_index_with_nothing_missing_is_not_reported_empty`,
/// `an_unreadable_folder_is_not_taken_for_an_empty_one`.
pub(super) async fn empty_reason(
    socket: &Path,
    store: &ProtectedStore,
    status: &Value,
) -> Option<String> {
    let walking = status.pointer("/stages/lexical/status") == Some(&json!("in_progress"))
        && status.get("stuck_mid_walk") != Some(&json!(true));
    if chunks(status) != Some(0) || walking {
        return None;
    }
    match admits_a_file(socket, store).await {
        Ok(false) => None,
        Ok(true) => Some(
            "The search index holds no documents, but the document folder has Markdown files"
                .into(),
        ),
        Err(e) => Some(format!("The search index is empty and unchecked: {e:#}")),
    }
}

/// Whether the document folder holds one Markdown file the index would admit.
async fn admits_a_file(socket: &Path, store: &ProtectedStore) -> anyhow::Result<bool> {
    let config = super::config(socket, store).await?;
    let root = store.root.clone();
    tokio::task::spawn_blocking(move || first_admitted(&root, &config)).await?
}

/// Walk `root` as trusty-search would, up to the first file it would index.
///
/// Why: trusty-search's walk is public only as a whole-tree listing.
/// What: its ignore files, pruned directories and file checks, then the
/// index's own lists from `config`. The legacy allowlist counts as none: it
/// is about to be cleared. An error is returned only when no file was found.
fn first_admitted(root: &Path, config: &Value) -> anyhow::Result<bool> {
    use trusty_search::{core::repo_config, service::walker};
    let flag = |key: &str| config.get(key).and_then(Value::as_bool).unwrap_or(true);
    let extensions = strings(config, "extensions");
    if !flag("include_docs") || !(extensions.is_empty() || extensions.contains(&"md")) {
        return Ok(false);
    }
    let owned = |key| -> Vec<String> { strings(config, key).into_iter().map(Into::into).collect() };
    let include = included(config);
    let everything = include.is_empty() || include == ["notes"];
    let globs = owned("exclude_globs");
    let skipped = match config.get("extra_skip_dirs") {
        Some(_) => owned("extra_skip_dirs"),
        None => walker::default_extra_skip_dirs(),
    };
    let root = root.canonicalize()?;
    let base = root.clone();
    let ignores = flag("respect_gitignore");
    let walk = ignore::WalkBuilder::new(&root)
        .standard_filters(ignores)
        .hidden(false)
        .require_git(false)
        .filter_entry(move |entry| {
            let rel = entry.path().strip_prefix(&base).unwrap_or(entry.path());
            !bookkeeping(entry.file_name()) && !walker::rel_path_in_skipped_dir(rel, &skipped)
        })
        .build();
    let mut unread = None;
    for entry in walk {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                unread.get_or_insert(e);
                continue;
            }
        };
        let path = entry.path();
        let rel = path.strip_prefix(&root).unwrap_or(path);
        if entry.file_type().is_some_and(|kind| kind.is_file())
            && path.extension().is_some_and(|ext| ext == "md")
            && (everything || include.iter().any(|p| *p == "." || rel.starts_with(p)))
            && !repo_config::path_matches_any_glob(rel, &globs)
            && !walker::should_skip_path(path)
            && entry.metadata().is_ok_and(|m| m.len() > 0)
        {
            return Ok(true);
        }
    }
    match unread {
        Some(e) => Err(anyhow::anyhow!(
            "the document folder could not be read: {e}"
        )),
        None => Ok(false),
    }
}
