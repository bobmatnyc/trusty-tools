//! Correct a stale `include_paths` on an own index, and report an empty one
//! (#13766).
//!
//! Why: an older `ta` registered its indexes with `include_paths: ["notes"]`.
//! A folder with no `notes/` then indexes nothing, and nothing said so.
//! What: [`stale_include`] finds exactly that value. The caller writes the
//! pending mark ([`mark`]) BEFORE it clears the value, because afterwards the
//! config no longer shows that the index was never filled. [`resume`] asks
//! for one reindex, never a forced one (#13768), and [`finish`] removes the
//! mark only once a walk begun after the correction has completed. A new
//! index owes its first reindex the same way ([`mark_new`]). [`correct_all`]
//! runs all of it for a daemon start (`super::at_start`).
//! [`empty_reason`] says why a ready index with 0 chunks is not healthy.
//! Test: `super::repair_tests`.

use super::load::{self, Registration, Unseen};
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

/// Times a bind sends a settings write, and then a reindex request, one second
/// apart, while search runs a walk of its own; a start has [`WAIT_LIMIT`].
pub(super) const BIND_TRIES: u32 = 5;

/// How long one request waits for a walk of search's own: twice the 1800 s
/// after which search ends a stalled walk (`DEFAULT_WALK_DEADLINE` there),
/// since the reindex around the walk goes on after it.
const WAIT_LIMIT: Duration = Duration::from_secs(2 * 1800);

/// Status reads in a row that may fail while a reindex is waited for.
const MISSES: u32 = 12;

/// One instance's own index and the log its lines go to.
pub(super) struct Own {
    pub(super) store: ProtectedStore,
    pub(super) log: Arc<InstanceLog>,
}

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

/// [`mark`] an index about to be created by `request`, unless its folder has
/// no file to admit; whether it did. An unreadable folder may hold one.
/// Test: `an_interrupted_first_fill_is_completed_by_a_later_start`,
/// `a_new_index_over_an_empty_folder_asks_for_no_reindex`.
pub(super) async fn mark_new(store: &ProtectedStore, request: &Value) -> anyhow::Result<bool> {
    let (root, request) = (store.root.clone(), request.clone());
    let found = tokio::task::spawn_blocking(move || first_admitted(&root, &request)).await?;
    let owed = found.unwrap_or(true);
    if owed {
        mark(store).await?;
    }
    Ok(owed)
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

/// Send `ask`, again while search refuses it since a reindex already runs.
///
/// Why: a load makes search walk an index with 0 chunks by itself, with the
/// old list, and its status does not show that walk (#4680 there).
/// What: at most `tries` times, `every` apart, and for [`WAIT_LIMIT`]; any
/// other answer is returned as it is. At the limit the caller logs the error,
/// and the mark stays.
/// Test: `a_walk_search_started_at_the_load_is_waited_out`,
/// `a_settings_write_refused_to_the_end_keeps_the_correction_owed`,
/// `a_start_stops_waiting_for_a_walk_that_does_not_end`.
async fn waited<T, F: Future<Output = anyhow::Result<T>>>(
    store: &ProtectedStore,
    tries: u32,
    every: Duration,
    ask: impl Fn() -> F,
) -> anyhow::Result<T> {
    let begun = tokio::time::Instant::now();
    let mut tried = 1;
    loop {
        match ask().await {
            Err(e) if already_running(&e) => {
                if begun.elapsed() >= WAIT_LIMIT {
                    let limit = WAIT_LIMIT.as_secs();
                    return Err(e.context(format!(
                        "not corrected, search still runs another reindex after {limit} s"
                    )));
                }
                if tried >= tries {
                    tracing::warn!(index_id = %store.index_id,
                        "document index: search still runs another reindex after {tried} tries, \
                         next try at the next bind or start");
                    return Err(e);
                }
            }
            other => return other,
        }
        tried += 1;
        tokio::time::sleep(every).await;
    }
}

/// `super::set_config`, [`waited`] for.
pub(super) async fn write_config(
    socket: &Path,
    store: &ProtectedStore,
    body: &Value,
    tries: u32,
    every: Duration,
) -> anyhow::Result<()> {
    let write = || super::set_config(socket, store, body.clone());
    waited(store, tries, every, write).await
}

/// [`resume`], [`waited`] for.
pub(super) async fn request(
    socket: &Path,
    store: &ProtectedStore,
    owed: bool,
    tries: u32,
    every: Duration,
) -> anyhow::Result<bool> {
    waited(store, tries, every, || resume(socket, store, owed)).await
}

/// Whether search refused since a reindex runs; the refusal has no data, and a
/// settings write words it differently from a reindex request.
fn already_running(failure: &anyhow::Error) -> bool {
    let words = [
        "reindex_already_running",
        "a reindex or component catch-up is already in progress",
    ];
    failure
        .downcast_ref::<search_rpc::SearchRpcError>()
        .is_some_and(|e| e.is_conflict() && words.iter().any(|w| e.message.starts_with(w)))
}

/// Ask for the reindex a pending mark owes; `true` when one was accepted.
///
/// Why: the request can fail, or the process can stop, after the config was
/// corrected; the mark then brings a later start or bind back here.
/// What: nothing without a mark. Unless `corrected` or created just now,
/// nothing while the index is building, and an index whose walk already
/// completed only loses its mark.
/// The mark gains `walk_before` after the daemon accepted the request: it
/// accepts one reindex per index, so every later walk is a corrected one.
/// Test: `an_interrupted_correction_is_filled_by_a_later_start`.
async fn resume(socket: &Path, store: &ProtectedStore, corrected: bool) -> anyhow::Result<bool> {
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

/// Remove the mark when `status` shows the job done; whether it did.
///
/// What: it is done once a walk other than `walk_before` ended with no error
/// and [`completed`], or the index has 0 chunks and the folder no file to
/// admit.
/// Test: `start_clears_the_legacy_include_paths_and_a_second_start_is_quiet`,
/// `an_empty_folder_is_corrected_once_and_not_reported`,
/// `a_clean_walk_with_no_chunks_ends_the_job_and_is_still_reported`,
/// `a_walk_that_did_not_end_cleanly_does_not_end_the_job`,
/// `a_reindex_that_did_not_complete_is_still_owed`.
async fn finish(socket: &Path, store: &ProtectedStore, status: &Value) -> anyhow::Result<bool> {
    let Some(mark) = pending(store).await? else {
        return Ok(true);
    };
    let absent = |key: &str| status.get(key).is_none_or(Value::is_null);
    let walk = status.get("last_walk_started_at").filter(|w| w.is_string());
    let ended = state(status) == Some("ready")
        && absent("last_walk_error")
        && absent("promotion_deferred")
        && mark
            .get("walk_before")
            .is_some_and(|before| walk.is_some_and(|walk| walk != before));
    let done = ended && completed(socket, store, status).await?
        || chunks(status) == Some(0) && !admits_a_file(socket, store).await?;
    if done {
        clear(store).await?;
    }
    Ok(done)
}

/// Whether the last reindex took every file it saw and kept the result.
///
/// Why: one stopped at the memory limit, or aborted since the watcher wrote
/// meanwhile, reads `ready` with no error too.
/// What: an aborted one puts the previous `stages` back, so its `completed_at`
/// is older than the walk. A stopped one is short of files, or its discarded
/// result had more `chunks` than the index holds. Search never counts a file
/// it cannot read as done, so those are not missing. A field that is absent or
/// odd means no. Chunks deleted later also read as no; the one reindex that
/// costs counts them again.
/// Test: `a_reindex_that_did_not_complete_is_still_owed`,
/// `an_index_the_watcher_changed_is_not_reindexed_at_every_start`,
/// `a_file_search_cannot_read_does_not_keep_the_reindex_owed`.
async fn completed(socket: &Path, store: &ProtectedStore, status: &Value) -> anyhow::Result<bool> {
    let time = |at: &str| {
        let text = status.pointer(at).and_then(Value::as_str)?;
        chrono::DateTime::parse_from_rfc3339(text).ok()
    };
    let count = |at: &str| status.pointer(at).and_then(Value::as_u64);
    let begun = time("/last_walk_started_at");
    let ended = time("/stages/lexical/completed_at");
    let kept = chunks(status).zip(count("/stages/lexical/chunks"));
    let files = count("/last_walk_files_seen").zip(count("/stages/lexical/files"));
    let Some((seen, done)) = files.filter(|(seen, _)| *seen > 0) else {
        return Ok(false);
    };
    if !begun.zip(ended).is_some_and(|(begun, ended)| ended > begun)
        || !kept.is_some_and(|(held, counted)| held >= counted)
    {
        return Ok(false);
    }
    Ok(done >= seen || unreadable(socket, store, seen - done).await?)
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
/// measured goes last. The next load or reindex is requested only after the
/// previous one ended or failed; when that end cannot be seen, the rest is
/// left to the next start. A request refused up to [`WAIT_LIMIT`] started
/// nothing, so the rest goes on. Every failure is logged.
/// Test: `a_start_corrects_the_smallest_folder_first_one_at_a_time`,
/// `an_unseen_end_stops_the_remaining_corrections`,
/// `a_load_with_no_end_leaves_the_rest_to_the_next_start`,
/// `a_start_stops_waiting_for_a_walk_that_does_not_end`.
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

/// Whether the index has the legacy list or a reindex still owed; reads only,
/// and loads nothing. A parked index whose list is not recorded may have it.
/// Test: `a_parked_index_that_needs_nothing_is_not_loaded`.
async fn needs_work(socket: &Path, store: &ProtectedStore) -> anyhow::Result<bool> {
    let config = match super::registered(socket, store).await? {
        Registration::Absent => return Ok(false),
        Registration::Loaded => super::config(socket, store).await?,
        Registration::Parked => match load::recorded(socket, store).await {
            Some(config) => config,
            None => return Ok(true),
        },
    };
    Ok(stale_include(store, &config) || pending(store).await?.is_some())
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
/// an error before any load or write. A parked index is loaded, and a running
/// reindex is waited out, since it may walk with the old list. Returns the same
/// status value as `super::at`.
/// Test: `start_clears_the_legacy_include_paths_and_a_second_start_is_quiet`,
/// `start_changes_nothing_on_a_foreign_root`,
/// `start_never_creates_an_unregistered_index`,
/// `a_failed_config_write_asks_for_no_reindex_and_is_retried`,
/// `a_start_loads_and_corrects_a_parked_legacy_index`.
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
    settled(socket, store, every).await?;
    let config = super::config(socket, store).await?;
    let corrected = stale_include(store, &config);
    if corrected {
        mark(store).await?;
        let mut body = json!({"include_paths": []});
        if let Some(globs) = super::completed_globs(&config) {
            body["exclude_globs"] = globs;
        }
        write_config(socket, store, &body, u32::MAX, every).await?;
        tracing::info!(index_id = %store.index_id, "cleared the legacy include_paths");
    }
    if request(socket, store, corrected, u32::MAX, every).await? {
        let status = settled(socket, store, every).await.map_err(Unseen)?;
        if !finish(socket, store, &status).await? {
            tracing::warn!(index_id = %store.index_id,
                "document index: the reindex did not complete, next try at the next start");
        }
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

/// Whether `missing` of the files the index would admit cannot be read as
/// text, as search reads them; no when the folder cannot be walked. Opens
/// every file up to the last missing one.
async fn unreadable(
    socket: &Path,
    store: &ProtectedStore,
    mut missing: u64,
) -> anyhow::Result<bool> {
    let config = super::config(socket, store).await?;
    let root = store.root.clone();
    let count = move |path: &Path| {
        missing -= u64::from(std::fs::read_to_string(path).is_err());
        missing == 0
    };
    let walk = move || admitted(&root, &config, count).unwrap_or(false);
    Ok(tokio::task::spawn_blocking(walk).await?)
}

/// Whether `root` holds one file trusty-search would index.
fn first_admitted(root: &Path, config: &Value) -> anyhow::Result<bool> {
    admitted(root, config, |_| true)
}

/// Walk `root` as trusty-search would, up to the first file it would index
/// and `wanted` accepts.
///
/// Why: trusty-search's walk is public only as a whole-tree listing.
/// What: its ignore files, pruned directories and file checks, then the
/// index's own lists from `config`. The legacy allowlist counts as none: it
/// is about to be cleared. An error is returned only when no file was found.
fn admitted(
    root: &Path,
    config: &Value,
    mut wanted: impl FnMut(&Path) -> bool,
) -> anyhow::Result<bool> {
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
            && wanted(path)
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
