//! Clear a stale `include_paths` on an own index, and report an empty one
//! (#13766).
//!
//! Why: an older `ta` registered its indexes with `include_paths: ["notes"]`.
//! A folder with no `notes/` then indexes nothing, and nothing said so.
//! What: [`stale_include`] finds exactly that value, and [`check_at_start`]
//! clears it at a daemon start. Neither asks for a reindex: the owner runs the
//! rebuild of each index by command. [`empty_reason`] says why a ready index
//! with 0 chunks is not healthy, so an index still to be rebuilt reads as not
//! connected. [`empty_text`] is the one wording of that state, shared with the
//! ask's document search (`crate::ask::okg_index`).
//! Test: `super::repair_tests`.

use super::OKG_EXCLUDE_GLOBS;
use super::load::{self, Registration};
use crate::knowledge::ProtectedStore;
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;
use trusty_common::search_rpc::SearchRpcError;

/// Times a start sends the correction while search answers a conflict: about
/// 10 minutes at the 5 s between tries that `super::at_start` uses.
pub(super) const CLEAR_TRIES: u32 = 120;

/// Marks an error as search refusing the correction, not a failed check.
#[derive(Debug, thiserror::Error)]
#[error("search refused to clear the legacy include_paths")]
pub(super) struct Refused;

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

/// Whether a parked own index may carry the legacy list, read from
/// trusty-search's registry file; loads nothing. An index whose list is not
/// recorded may have it.
/// Test: `a_parked_index_that_needs_nothing_is_not_loaded`.
pub(super) async fn parked_is_stale(socket: &Path, store: &ProtectedStore) -> bool {
    match load::recorded(socket, store).await {
        Some(config) => stale_include(store, &config),
        None => true,
    }
}

/// Clear the legacy list on the own index at a daemon start; never creates it.
///
/// Why: the confirmed bind was the only place that corrected an index, and an
/// instance set up long ago never binds again.
/// What: an unregistered index is reported and left alone, a foreign root is
/// an error before any load or write. A parked index is loaded, `every` apart
/// between loading queries. [`clear_legacy`] makes the one settings change;
/// nothing else is written and no reindex is asked for. Returns the same
/// status value as `super::at`.
/// Test: `start_clears_the_legacy_include_paths_and_a_second_start_is_quiet`,
/// `start_changes_nothing_on_a_foreign_root`,
/// `start_never_creates_an_unregistered_index`,
/// `a_failed_config_write_asks_for_no_reindex_and_is_retried`,
/// `a_start_loads_and_corrects_a_parked_legacy_index`,
/// `a_start_writes_only_the_cleared_include_paths`.
pub(super) async fn check_at_start(
    socket: &Path,
    store: &ProtectedStore,
    every: Duration,
) -> anyhow::Result<Value> {
    match super::registered(socket, store).await? {
        Registration::Absent => return Ok(load::unlisted(socket, store).await),
        Registration::Parked => load::load(socket, store, load::TRIES, every).await?,
        Registration::Loaded => {}
    }
    clear_legacy(socket, store, every).await?;
    super::verdict(socket, store).await
}

/// Clear the legacy list of the loaded own index, if it has it.
///
/// Why: a load makes search walk an index with 0 chunks by itself, and search
/// answers a settings write with a conflict until that walk ends (#13766).
/// What: a conflict is tried again, `every` apart and [`CLEAR_TRIES`] times at
/// most; any other error is returned at once. Each try first reads the list
/// again, so a value set in the meantime is kept, and each wait ends with a
/// check that the index is still loaded with the own root. A write that search
/// refused is returned as [`Refused`].
/// Test: `a_correction_refused_by_a_running_walk_is_tried_again`,
/// `a_conflict_past_the_bound_is_reported_as_refused`,
/// `a_refusal_other_than_a_conflict_is_not_tried_again`,
/// `a_value_set_during_the_wait_is_kept`,
/// `an_index_that_changes_root_during_the_wait_is_not_written`.
async fn clear_legacy(
    socket: &Path,
    store: &ProtectedStore,
    every: Duration,
) -> anyhow::Result<()> {
    let mut tried = 1;
    while stale_include(store, &super::config(socket, store).await?) {
        // #13766: the only settings change; the owner runs the rebuild.
        let Err(e) = super::set_config(socket, store, json!({"include_paths": []})).await else {
            tracing::info!(index_id = %store.index_id,
                "cleared the legacy include_paths; the index needs a rebuild");
            return Ok(());
        };
        let Some(refusal) = e.downcast_ref::<SearchRpcError>() else {
            return Err(e);
        };
        if !refusal.is_conflict() || tried >= CLEAR_TRIES {
            return Err(e.context(Refused));
        }
        tried += 1;
        tokio::time::sleep(every).await;
        anyhow::ensure!(
            super::registered(socket, store).await? == Registration::Loaded,
            "Search unloaded the index before the legacy include_paths could be cleared"
        );
    }
    Ok(())
}

/// The chunk count of a status reply; `None` when search gave none.
pub(crate) fn chunks(status: &Value) -> Option<u64> {
    status.get("chunk_count").and_then(Value::as_u64)
}

/// The command that rebuilds the index `index_id`. It takes the folder from
/// the registration, so the text needs no local path.
/// Test: `the_rebuild_command_is_one_the_search_cli_accepts`.
pub(crate) fn rebuild_command(index_id: &str) -> String {
    format!("trusty-search reindex --index {index_id}")
}

/// What to tell the owner about an index with 0 chunks rooted at `root`;
/// `None` when the folder holds no file it would admit.
///
/// Why: #13766 — the start check, the index status and a document search
/// report one state, so they use one text.
/// What: `config` is the index's settings reply. The text names no local
/// path; the reason a folder or `config` could not be read is only logged.
/// Test: `an_empty_index_over_documents_is_not_connected_and_says_why`,
/// `an_unreadable_folder_is_not_taken_for_an_empty_one`,
/// `crate::ask::tests::okg_index_tests::an_empty_index_over_documents_is_never_no_matches`.
pub(crate) async fn empty_text(
    root: &Path,
    index_id: &str,
    config: anyhow::Result<Value>,
) -> Option<String> {
    let admits = match config {
        Ok(config) => admits_a_file(root, config).await,
        Err(e) => Err(e),
    };
    match admits {
        Ok(false) => None,
        Ok(true) => Some(format!(
            "the document index is empty and needs a rebuild. It holds no documents, but the \
             document folder does. To rebuild it, run `{}`",
            rebuild_command(index_id)
        )),
        Err(e) => {
            tracing::warn!(%index_id, "document index: 0 chunks, and its folder is unchecked: {e:#}");
            Some(
                "the document index holds no documents, and it is not known whether any are \
                 missing: the document folder or the index settings could not be read"
                    .into(),
            )
        }
    }
}

/// Why a ready index must not read as connected; `None` when it may.
///
/// What: only an index with 0 chunks and no walk under way is looked at. It
/// is reported when its folder holds a file it would admit, and, in other
/// words, when the folder cannot be read ([`empty_text`]).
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
    let config = super::config(socket, store).await;
    empty_text(&store.root, &store.index_id, config).await
}

/// Whether `root` holds one Markdown file an index with `config` would admit.
async fn admits_a_file(root: &Path, config: Value) -> anyhow::Result<bool> {
    let root = root.to_path_buf();
    tokio::task::spawn_blocking(move || first_admitted(&root, &config)).await?
}

/// Whether `name` is one of the OKG's bookkeeping trees.
fn bookkeeping(name: &std::ffi::OsStr) -> bool {
    OKG_EXCLUDE_GLOBS
        .iter()
        .any(|glob| name == glob.trim_end_matches("/**"))
}

/// Walk `root` as trusty-search would, up to the first file it would index.
///
/// Why: trusty-search's walk is public only as a whole-tree listing.
/// What: its ignore files, pruned directories and file checks, then the
/// index's own lists from `config`. The legacy allowlist counts as none: a
/// start clears it. An error is returned only when no file was found.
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
