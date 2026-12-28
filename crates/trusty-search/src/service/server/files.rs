//! File-level index operations: index-file, remove-file, chunk listing,
//! grep, and call-chain traversal.
//!
//! Why: Groups the handlers that operate on individual files or the chunk
//! corpus (`POST /index-file`, `POST /remove-file`, `GET /chunks`,
//! `POST /grep`, `GET /call_chain`) into one focused module.
//! What: the transport-free cores behind the index-file, remove-file, chunks,
//! grep and call-chain routes, `grep_one_index`, and their param types. #9939:
//! the test-only axum handlers that wrapped them are gone.
//! Test: `grep_endpoint_returns_matches` and related.
use axum::{http::StatusCode, Json};
use serde::Deserialize;
use std::sync::Arc;

use crate::core::registry::{IndexHandle, IndexId};

use super::deferred_reindex::{loaded_or_deferred, Change};
use super::helpers::file_is_within_any_root;
use super::router::{IndexFileRequest, RemoveFileRequest};
use super::state::SearchAppState;

/// The body `POST /indexes/{id}/index-file` serves, without the transport
/// (#6285 slice 4).
///
/// Why: `search.index.file.put` is the same write over the socket. The failure
/// that matters is the one #5061 named — a write that never landed reported as
/// one that did — so the error arm returning `index_file_failed` rather than
/// `indexed: true` has to be the SAME arm on both transports.
/// What: the former `index_file_handler`'s whole body, with the refusal as its
/// HTTP status beside its body. #8976: `indexed` is `true` only when chunks
/// landed (or a tombstone removed them); a zero-chunk write answers
/// `indexed: false` with a `reason`, and every body carries `chunks`. #8922:
/// a path the walker excludes, or sops content, is refused with 403. #9510:
/// the path goes through [`super::remove_path::index_key`] first, so an
/// absolute in-root path replaces the file's root-relative chunks and one
/// outside the root answers 400; `path` in the reply echoes the request. A
/// copy stored under the verbatim absolute key before #9510 is purged first,
/// and on an excluded-path 403 too. #10738: a success reply adds
/// `content_sha256` (the indexed bytes) and the index `identity`. #14864:
/// content [`crate::service::walker::should_skip_content`] reads as minified
/// is not indexed; the 200 body answers `indexed: false`, `chunks: 0`,
/// `reason: "minified"`, and chunks an earlier write left stay.
/// Test: `index_file_by_an_absolute_in_root_path_replaces_its_chunks_9510`,
/// `an_index_file_push_of_minified_content_indexes_nothing_and_says_so`,
/// `put_reply_carries_the_sha256_of_the_content_and_the_identity`,
/// `concurrent_puts_to_one_path_store_the_hash_of_the_committed_chunks`,
/// `index_file_by_an_absolute_path_purges_a_pre_fix_verbatim_key_9510`,
/// `index_file_excluded_by_an_absolute_path_purges_a_pre_fix_verbatim_key_9510`,
/// `index_file_refuses_an_absolute_path_outside_the_root_9510`,
/// `index_file_over_the_socket_matches_the_http_body`,
/// `pushed_write_to_an_excluded_path_is_refused_and_purged`,
/// `index_file_reports_chunks_and_never_indexes_an_empty_file`,
/// `a_write_against_an_unknown_index_is_refused_and_indexes_nothing` in
/// `crate::service::rpc::writes`.
pub(crate) async fn index_file_report(
    state: &Arc<SearchAppState>,
    id: &str,
    req: IndexFileRequest,
) -> Result<serde_json::Value, (StatusCode, serde_json::Value)> {
    let index_id = IndexId::new(id);
    // #5349: the write path drives the same lazy load the read path drives —
    // a cold-parked index is reloaded here, not reported as unwritable.
    // #14185: a write refused while loading may be owed a reindex.
    let handle = loaded_or_deferred(state, &index_id, Change::Put(&req)).await?;
    // #9510: an absolute in-root path is written under its root-relative key,
    // the one the watcher and reindex store; one outside the root is a 400.
    let key = super::remove_path::index_key(&index_id.0, &handle.roots(), &req.path)?;
    // #3049: hold the teardown lock's shared side across the write so a
    // concurrent DELETE cannot remove_dir_all this index's data mid-write.
    let _teardown_guard = crate::service::reindex::acquire_index_teardown_read(&index_id).await;
    let indexer = handle.indexer.read().await;
    let failed = |e: anyhow::Error| {
        // #5061: a write that failed must say so — the caller cannot infer
        // it from a bare 500, and it has no other signal that the file it
        // just pushed never landed.
        tracing::warn!(
            index_id = %index_id,
            path = %req.path,
            error = %e,
            "index-file failed"
        );
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            serde_json::json!({
                "error": "index_file_failed",
                "index_id": index_id.0,
                "path": req.path,
                // #8976: the error body says outright that nothing landed.
                "indexed": false,
                "message": e.to_string(),
            }),
        )
    };
    // #8922: the walker's admission decision gates a pushed write too.
    let gated = crate::service::write_admission::gate(&handle, &indexer, &key, &req.content).await;
    if let Err((status, mut body)) = gated {
        // #9510: a refusal echoes the path as sent, not the stored key, and an
        // excluded one also purges the verbatim key; a failed purge is a 500.
        body["path"] = req.path.as_str().into();
        if body["reason"] == "excluded_path" {
            let purge =
                super::remove_path::purge_verbatim_key(&indexer, &index_id, &req.path, &key);
            let removed = purge.await.map_err(failed)? as u64;
            body["removed_chunks"] =
                (body["removed_chunks"].as_u64().unwrap_or(0) + removed).into();
        }
        return Err((status, body));
    }
    // #9510: purge a pre-fix copy under the verbatim absolute key first, under
    // this guard; a failed purge is a 500 and nothing is written.
    super::remove_path::purge_verbatim_key(&indexer, &index_id, &req.path, &key)
        .await
        .map_err(failed)?;
    // #14864: minified content is skipped, as the full reindex and the watcher
    // skip it. Nothing is written; the 200 body names it with a `reason`.
    let minified = crate::service::walker::skip_minified_content(
        "index-file",
        std::path::Path::new(&key),
        &req.content,
    );
    let fields = if minified {
        minified_skip_fields()
    } else {
        // #10738: the write core forgets and records the path's content hash
        // under the path's write lock, for this put and the watcher and reconcile.
        let outcome = indexer
            .index_file_outcome(&key, &req.content)
            .await
            .map_err(failed)?;
        // #8922: sops content is refused like an excluded path, not a quiet 200.
        if outcome == crate::core::indexer::IndexFileOutcome::SopsEncrypted {
            use crate::service::write_admission::{refusal, Refusal};
            return Err(refusal(&index_id.0, &req.path, Refusal::SopsEncrypted, 0));
        }
        outcome.report_fields()
    };
    // #10738: the reply carries the indexed bytes' hash and the identity.
    let content_sha256 = crate::service::reindex::hash::hash_content(&req.content);
    // #8976: `indexed` follows the outcome; `chunks`/`reason` are additive.
    let mut body = serde_json::Map::new();
    body.insert("index_id".into(), index_id.0.clone().into());
    body.insert("path".into(), req.path.into());
    body.extend(fields);
    body.insert("content_sha256".into(), content_sha256.into());
    crate::service::index_identity::insert_into(&index_id.0, &mut body);
    Ok(serde_json::Value::Object(body))
}

/// The outcome fields of a push skipped as minified content (#14864).
///
/// Why: a skip is the zero-chunk shape every other not-indexed write answers
/// (#8976), so a caller reads it with no new error class.
/// What: `indexed: false`, `chunks: 0`, `reason: "minified"`.
/// Test: `an_index_file_push_of_minified_content_indexes_nothing_and_says_so`.
fn minified_skip_fields() -> serde_json::Map<String, serde_json::Value> {
    let mut fields = serde_json::Map::new();
    fields.insert("indexed".into(), false.into());
    fields.insert("chunks".into(), 0.into());
    fields.insert("reason".into(), "minified".into());
    fields
}

/// The body `POST /indexes/{id}/remove-file` serves, without the transport
/// (#6285 slice 4).
///
/// Why and What: the delete half of [`index_file_report`]'s contract — same
/// callers, same lazy load, same residency verdict, and the same rule that a
/// removal which failed never reports a chunk count. #9236: the path goes
/// through [`super::remove_path::remove_keys`] first, so an absolute in-root
/// path removes its stored keys and one outside the root answers 400. The
/// delete also forgets the key's content hash, so the next reindex indexes
/// the file again. #11096: the chunks and the hash leave in one redb
/// transaction, so a 500 keeps both and the request is safe to retry.
/// Test: `remove_file_over_the_socket_matches_the_http_body`,
/// `a_write_against_an_unknown_index_is_refused_and_indexes_nothing` in
/// `crate::service::rpc::writes`;
/// the #9230 stamp by `remove_file_report_stamps_only_a_committed_delete`;
/// the #9236 paths by `remove_file_takes_an_absolute_in_root_path_9236`,
/// `remove_file_refuses_a_path_outside_the_root_9236` and
/// `remove_file_refuses_a_relative_path_outside_the_root_9236`; the hash by
/// `remove_file_forgets_the_hash_so_a_reindex_restores_it_9236`; the one
/// transaction by
/// `remove_file_fault_in_the_hash_delete_keeps_chunks_and_hash_11096` and
/// `remove_file_drops_chunk_rows_and_hash_row_together_11096`.
pub(crate) async fn remove_file_report(
    state: &Arc<SearchAppState>,
    id: &str,
    req: RemoveFileRequest,
) -> Result<serde_json::Value, (StatusCode, serde_json::Value)> {
    let index_id = IndexId::new(id);
    // #5349: see the sibling handler — a delete drives the load too, so the two
    // halves of the incremental contract cannot disagree about reachability.
    // #14185: a removal refused while loading may be owed a reindex.
    let change = Change::Remove(std::slice::from_ref(&req.path));
    let handle = loaded_or_deferred(state, &index_id, change).await?;
    // #9236: an absolute in-root path is removed under its stored key; one
    // outside the root is a 400 naming the accepted forms, not a silent 0.
    let keys = super::remove_path::remove_keys(&index_id.0, &handle.roots(), &req.path)?;
    // #3049: see the sibling handler — same guard, same reason.
    let _teardown_guard = crate::service::reindex::acquire_index_teardown_read(&index_id).await;
    let indexer = handle.indexer.read().await;
    // #5061: see the sibling handler — a silent 500 leaves the caller
    // believing a deletion landed when it did not.
    let failed = |e: anyhow::Error| {
        tracing::warn!(
            index_id = %index_id,
            path = %req.path,
            error = %e,
            "remove-file failed"
        );
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            serde_json::json!({
                "error": "remove_file_failed",
                "index_id": index_id.0,
                "path": req.path,
                "message": e.to_string(),
            }),
        )
    };
    let mut removed = 0;
    for key in &keys {
        // #9230: fail-closed. A delete redb refused answers 500
        // `remove_file_failed` with the file's chunks and hash still indexed.
        // #11096: the chunks and the hash leave in one transaction, so no
        // failure leaves the chunks gone and the hash kept.
        let (count, committed) = indexer.remove_file_committed(key).await.map_err(failed)?;
        // #9230: only a delete whose rows left redb moves `reindexed_unix`.
        if committed {
            indexer.record_incremental_commit(key).await;
        }
        removed += count;
    }
    Ok(serde_json::json!({
        "index_id": index_id.0,
        "path": req.path,
        "removed_chunks": removed,
    }))
}

/// Render a chunk enumeration's corpus-read failure through the shared builder
/// (#6043; field shape unified by #5917).
///
/// Why: this file used to build the `index_corpus_unavailable` body itself,
/// sending only `retryable` while `degraded::corpus_failure_response` sent only
/// `failure_kind` + `transient` — two bodies under one error code that a caller
/// could not branch on uniformly. One builder is the fix; this wrapper keeps
/// the enumeration handlers' `warn` at the site that has the enumeration
/// context.
/// Test: the offset path's refusal reaches this builder via
/// `core::indexer::tests_cursor::enumerate_chunks_errors_when_rehydrate_did_not_commit`.
/// The cursor path's redb arm has no direct test — see
/// `CodeIndexer::enumerate_chunks_after` for why fixture-injecting a redb read
/// fault is not reachable.
fn corpus_read_failure_report(
    index_id: &str,
    err: &anyhow::Error,
) -> (StatusCode, serde_json::Value) {
    tracing::warn!("index '{index_id}': chunk enumeration failed: {err:#}");
    let (status, body) =
        super::degraded::corpus_read_failure_response(index_id, &format!("{err:#}"));
    (status, body.0)
}

/// Query params for `GET /indexes/:id/chunks` (issue #54, #1325).
///
/// Why: the original `offset`/`limit` pair forced an O(N log N) full-corpus
/// scan-and-sort per page, which 502'd at deep offsets (`offset=304000`) on
/// large indexes (issue #1325). `after` adds opt-in cursor pagination keyed on
/// the chunk's stable `id`, served by an indexed redb B-tree seek — O(page)
/// per call. `offset` is retained verbatim for back-compat.
/// What: `offset` (default 0), `limit` (default 100, clamped to 1000), and the
/// optional `after` cursor. When `after` is present it takes precedence and
/// `offset` is ignored.
/// Test: `test_get_index_chunks_paginates` (offset) and
/// `chunks_endpoint_cursor_*` server tests (cursor).
#[derive(Deserialize)]
pub struct ChunksParams {
    #[serde(default)]
    pub offset: usize,
    #[serde(default = "default_chunks_limit")]
    pub limit: usize,
    /// Opaque forward cursor (a chunk `id`). When set, the page is the rows
    /// strictly after this id in ascending key order; `offset` is ignored.
    #[serde(default)]
    pub after: Option<String>,
    /// #7677: restrict the enumeration to chunks under this path prefix,
    /// matched at a path-segment boundary. Absent means the whole corpus.
    #[serde(default)]
    pub path_prefix: Option<String>,
}

fn default_chunks_limit() -> usize {
    100
}

/// Hard ceiling on a single `chunks` page so a misconfigured client can't pull
/// the entire corpus into one response. Mirrored in the `list_chunks` MCP tool.
const MAX_CHUNKS_LIMIT: usize = 1_000;

/// The body `GET /indexes/{id}/chunks` serves, without the transport
/// (#6285 slice 2).
///
/// Why: `search.chunks.list` pages the same corpus over the socket. The two
/// pagination modes disagree on ordering by design, so a second implementation
/// would be the one place a caller could silently lose or duplicate rows.
/// What: the former `get_index_chunks_handler`'s whole body, including the
/// `MAX_CHUNKS_LIMIT` clamp and the mode selection.
/// Test: `chunks_over_the_socket_matches_the_http_body`.
pub(crate) async fn index_chunks_report(
    state: &Arc<SearchAppState>,
    id: &str,
    params: &ChunksParams,
) -> Result<serde_json::Value, (StatusCode, serde_json::Value)> {
    let index_id = IndexId::new(id);
    // #4715: 404 must mean "no such index anywhere", not "not resident" —
    // see `index_status_report` for why the MCP layer depends on that.
    // #5061: the miss now carries a body, via the builder all three
    // non-reloading endpoints share.
    let handle = match state.registry.get(&index_id) {
        Some(h) => h,
        None => {
            let (status, body) =
                super::degraded::residency_miss_response(&state.cold_store, &index_id);
            return Err((status, body.0));
        }
    };
    // #6581: M005 clears the corpus and re-chunks it in batches, so a page read
    // mid-pass reports a partial corpus as the whole one — `total` included, and
    // an exporter walking the cursor to exhaustion records the loss as fact.
    if let Some((status, body)) = super::degraded::migration_refusal(&index_id.0, &handle).await {
        return Err((status, body.0));
    }
    let limit = params.limit.min(MAX_CHUNKS_LIMIT);
    // #7677: the indexer normalizes the prefix against its own `root_path`, so
    // the handler forwards the caller's string verbatim.
    let scope = params.path_prefix.as_deref();
    let indexer = handle.indexer.read().await;
    // #10533: a page read is use; the residency grace period reads this clock.
    indexer.touch_activity();
    // #10534: and the retention clock reads the persisted stamp.
    super::query_stamp::record_query_stamp(state, &index_id).await;

    // Cursor mode (issue #1325): opt-in by sending the `after` param at all —
    // even an empty string, which means "start from the first chunk". The
    // cursor path orders strictly by `chunk_id` (the redb B-tree key) and does
    // an indexed seek, so it is O(page) at any depth. An empty cursor is
    // treated as "no cursor" (first page); a non-empty cursor resumes strictly
    // after that id. NOTE: cursor order (by id) differs from offset order (by
    // file, start_line), so a client must pick ONE mode and page consistently;
    // do not seed a cursor walk from an offset response.
    if let Some(cursor) = params.after.as_deref() {
        let after = if cursor.is_empty() {
            None
        } else {
            Some(cursor)
        };
        let (total, chunks, next_cursor) = indexer
            .enumerate_chunks_after_under(after, limit, scope)
            .await
            .map_err(|e| corpus_read_failure_report(&index_id.0, &e))?;
        let mut body = serde_json::json!({
            "index_id": index_id.0,
            "total": total,
            "offset": params.offset,
            "limit": limit,
            "chunks": chunks,
            "next_cursor": next_cursor,
        });
        echo_path_prefix(&mut body, scope);
        return Ok(body);
    }

    // Offset mode (issue #54): retained verbatim for back-compat. `next_cursor`
    // is always null here — offset and cursor use different orderings, so we do
    // not imply that a cursor walk can continue from an offset page (that would
    // drop or duplicate rows). Clients wanting fast deep pagination should use
    // the cursor mode from the start (`after=`).
    let (total, chunks) = indexer
        .enumerate_chunks_under(params.offset, limit, scope)
        .await
        .map_err(|e| corpus_read_failure_report(&index_id.0, &e))?;
    let mut body = serde_json::json!({
        "index_id": index_id.0,
        "total": total,
        "offset": params.offset,
        "limit": limit,
        "chunks": chunks,
        "next_cursor": serde_json::Value::Null,
    });
    echo_path_prefix(&mut body, scope);
    Ok(body)
}

/// Echo an ACTIVE `path_prefix` back into a `chunks` body (#7677).
///
/// Why: a client must be able to tell a scoped `total` from a whole-corpus one.
/// What: inserts the key only when the filter is set, so an unfiltered
/// response is byte-identical to the pre-#7677 shape.
/// Test: `chunks_endpoint_without_path_prefix_keeps_the_legacy_body`.
fn echo_path_prefix(body: &mut serde_json::Value, scope: Option<&str>) {
    if let (Some(prefix), Some(map)) = (scope, body.as_object_mut()) {
        map.insert(
            "path_prefix".into(),
            serde_json::Value::String(prefix.to_string()),
        );
    }
}

/// Grep a single index's files and append hits into `out`, honouring the
/// remaining `max_results` budget.
///
/// Why: both the per-index (`POST /indexes/:id/grep`) and the global
/// (`POST /grep`) handlers need the identical "for every file the index knows
/// about, read it from disk and run the matcher" loop. Factoring it out keeps
/// the two handlers thin and guarantees they behave identically.
/// What: reads the index's distinct file set through
/// `CodeIndexer::indexed_file_set` (no rehydrate of an evicted corpus), then for each file
/// that passes the glob filter and lives within the index root, reads the file
/// fresh from disk under `root_path` and runs [`grep::grep_file_content`]. Files
/// that fail the glob, escape the root, or can't be read are skipped silently
/// (a read failure is logged at debug — the file may have been deleted since it
/// was indexed). Greps the real on-disk bytes, so no embedding is required and
/// line numbers are exact. Stops once `out.len()` reaches `max_results`.
///
/// Errors when the index's corpus cannot be read (#5917): the file set comes
/// from the chunk corpus, so an unreadable one greps nothing and reports
/// `{matches: [], total: 0}` — "this literal is nowhere in your code" for a
/// corpus that was never scanned.
/// Test: `grep::tests` covers the matcher; `grep_endpoint_*` server integration
/// tests cover the file-walking + glob + root-confinement behaviour;
/// `grep_over_an_unreadable_corpus_returns_503_naming_the_index` covers the
/// refusal.
async fn grep_one_index(
    handle: &IndexHandle,
    compiled: &crate::service::grep::CompiledGrep,
    out: &mut Vec<crate::service::grep::GrepMatch>,
    max_results: usize,
) -> anyhow::Result<crate::service::grep::GrepScanCounts> {
    let mut counts = crate::service::grep::GrepScanCounts::default();
    if out.len() >= max_results {
        return Ok(counts);
    }
    // #8266: the sorted, distinct file set, read without rehydrating an
    // evicted corpus — each file is then read and scanned exactly once.
    let files = {
        let indexer = handle.indexer.read().await;
        // #10533: a grep is use; the residency grace period reads this clock.
        indexer.touch_activity();
        indexer.indexed_file_set().await?
    };
    counts.corpus_files = files.len();

    for rel in files {
        if out.len() >= max_results {
            return Ok(counts);
        }
        // Glob filter (cheap) before defense-in-depth root confinement.
        // #7674: `_in_root` so an absolute glob — the spelling `search` reports
        // in its own `file` field — resolves against this index's root.
        if !compiled.path_matches_in_root(&rel, &handle.root_path) {
            continue;
        }
        counts.glob_matched_files += 1;
        // #7434: any-of-N containment; `@root<n>/…` opens under its own root.
        if !file_is_within_any_root(&rel, &handle.root_path, &handle.additional_roots) {
            continue;
        }
        let abs = handle.roots().resolve_absolute(&rel);
        // Pascal sources decode from Windows-1252, as at index time.
        match crate::core::extract::read_text(&abs).await {
            Ok(content) => {
                crate::service::grep::grep_file_content(&rel, &content, compiled, out, max_results);
            }
            Err(e) => {
                tracing::debug!(
                    file = %rel,
                    error = %e,
                    "grep: skipping unreadable file (deleted or non-UTF-8 since index time)"
                );
            }
        }
    }
    Ok(counts)
}

/// Render a grep or call-chain corpus-read failure as the shared 503 (#5917).
///
/// Why: both grep cores and `call_chain_report` need the identical mapping,
/// and BOTH sub-cases belong under one shape. `ensure_corpus_view_is_current`
/// raises a typed `CorpusReadUnavailable` for a read that FAILED and an untyped
/// bail for a rehydrate still in flight past the retry budget — but a caller
/// cannot act on that distinction any differently, and the MCP layer classifies
/// only a 503, so answering the untyped arm with a bespoke 500 would reach an
/// MCP caller as an unstructured transport error. The sibling `/chunks` wrapper
/// already treats both as `index_corpus_unavailable`; this matches it, so all
/// four corpus-backed surfaces agree on both sub-cases.
/// Test: `grep_over_an_unreadable_corpus_returns_503_naming_the_index`,
/// `global_grep_over_an_unreadable_corpus_returns_503`,
/// `call_chain_over_an_unreadable_corpus_is_503_not_404`.
fn corpus_backed_read_error(
    index_id: &str,
    err: &anyhow::Error,
) -> (StatusCode, Json<serde_json::Value>) {
    tracing::warn!("index '{index_id}': corpus-backed read failed: {err:#}");
    super::degraded::corpus_read_failure_response(index_id, &format!("{err:#}"))
}

/// The body `POST /indexes/{id}/grep` serves, without the transport
/// (#6285 slice 3).
///
/// Why: `search.grep` answers the same question over the socket. One body is
/// what stops the two transports compiling the same pattern into different
/// matchers, or one reporting an unreadable corpus as zero matches.
/// What: the former `grep_handler`'s whole body. A refusal keeps its HTTP status
/// beside its body, because that status is what
/// [`crate::service::rpc::error::rpc_error_from_http`] turns into the JSON-RPC
/// code — so a cold-parked index is the retryable 503 class on both.
/// Test: `grep_over_the_socket_matches_the_http_body`,
/// `a_bad_regex_reports_invalid_params_on_both_transports`.
pub(crate) async fn grep_report(
    state: &Arc<SearchAppState>,
    id: &str,
    req: crate::service::grep::GrepRequest,
) -> Result<crate::service::grep::GrepResponse, (StatusCode, serde_json::Value)> {
    // Issue #882: empty / whitespace-only patterns match every line in every
    // file, producing a meaningless dump of the entire corpus.
    if req.pattern.trim().is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            serde_json::json!({ "error": "pattern must not be empty" }),
        ));
    }
    let compiled = crate::service::grep::CompiledGrep::compile(&req).map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            serde_json::json!({ "error": e.to_string() }),
        )
    })?;
    let index_id = IndexId::new(id.to_string());
    // #4715: same rule as `index_status_report` — a cold-parked index exists.
    // #5061: the three-way verdict (and the `restore_via` hint that tells a
    // caller a plain `search` reloads a cold-parked index) now lives in one
    // builder, so this handler cannot drift from its two neighbours.
    let handle = match state.registry.get(&index_id) {
        Some(h) => h,
        None => {
            let (status, body) =
                super::degraded::residency_miss_response(&state.cold_store, &index_id);
            return Err((status, body.0));
        }
    };

    // #6581: grep derives its file set from the chunk corpus, so a pass that has
    // emptied it greps nothing and answers `{matches: [], total: 0}` — the same
    // "your literal is nowhere in your code" disguise the #5917 refusal below
    // covers for a corpus that cannot be read at all.
    if let Some((status, body)) = super::degraded::migration_refusal(&index_id.0, &handle).await {
        return Err((status, body.0));
    }

    // #10534: a grep is use; the retention clock reads this stamp.
    super::query_stamp::record_query_stamp(state, &index_id).await;
    let started = std::time::Instant::now();
    let mut matches = Vec::new();
    // #5917: an unreadable corpus greps no files at all. Reporting that as
    // zero matches tells the caller its literal is nowhere in the code.
    let counts = grep_one_index(&handle, &compiled, &mut matches, req.max_results)
        .await
        .map_err(|e| {
            let (status, body) = corpus_backed_read_error(&index_id.0, &e);
            (status, body.0)
        })?;
    let truncated = matches.len() >= req.max_results;
    tracing::info!(
        index_id = %index_id,
        matches = matches.len(),
        truncated = truncated,
        // #7674: a glob that selected nothing is the difference between "absent"
        // and "excluded"; log it so the server side can see it too.
        glob_matched_files = counts.glob_matched_files,
        latency_ms = started.elapsed().as_millis() as u64,
        "grep"
    );
    let total = matches.len();
    Ok(crate::service::grep::GrepResponse {
        matches,
        total,
        truncated,
        // #7674: present whenever a glob was supplied, so `total: 0` is never
        // ambiguous between "no hits" and "the glob excluded every file".
        meta: compiled.glob_meta(counts),
    })
}

/// [`GrepResponse`](crate::service::grep::GrepResponse) plus how many requested
/// indexes were not read (#14545).
///
/// Why: a parked index has no matches to show, which reads as "the pattern is
/// nowhere". The count is not a field of the public struct, which callers can
/// build.
/// What: `cold_indexes_skipped` is in the reply only when it is above zero. A
/// search on such an index loads it.
/// Test: `a_global_grep_reports_a_parked_index`.
#[derive(Debug, serde::Serialize)]
pub(crate) struct GlobalGrepReply {
    #[serde(flatten)]
    response: crate::service::grep::GrepResponse,
    #[serde(skip_serializing_if = "is_zero")]
    cold_indexes_skipped: usize,
}

impl std::ops::Deref for GlobalGrepReply {
    type Target = crate::service::grep::GrepResponse;

    fn deref(&self) -> &Self::Target {
        &self.response
    }
}

/// `true` for `0`, so [`GlobalGrepReply`] leaves the count out.
fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// The body `POST /grep` serves, without the transport (#6285 slice 3).
///
/// Why: `search.grep.all` answers the same question over the socket. The
/// fan-out's tolerance rules — an unknown `index_id` narrows to nothing rather
/// than 404-ing, one unreadable corpus refuses the whole sweep — are exactly the
/// kind a second implementation would get subtly wrong.
/// What: the former `global_grep_handler`'s whole body.
/// #14545: an index that is parked, or parks during the sweep, is not read; it
/// counts in `cold_indexes_skipped`.
/// Test: `global_grep_over_the_socket_matches_the_http_body`,
/// `a_global_grep_reports_a_parked_index`.
pub(crate) async fn global_grep_report(
    state: &Arc<SearchAppState>,
    req: crate::service::grep::GrepRequest,
) -> Result<GlobalGrepReply, (StatusCode, serde_json::Value)> {
    // Issue #882: same guard as grep_report — an empty pattern matches every line.
    if req.pattern.trim().is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            serde_json::json!({ "error": "pattern must not be empty" }),
        ));
    }
    let compiled = crate::service::grep::CompiledGrep::compile(&req).map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            serde_json::json!({ "error": e.to_string() }),
        )
    })?;

    // #14545: parked indexes are not read here, so the answer counts them.
    let only = req.index_id.as_deref();
    let mut unread =
        super::fanout_deadline::UnreadIndexes::list(state, |id| only.is_none_or(|only| id == only));

    let started = std::time::Instant::now();
    let mut matches = Vec::new();
    // #7674: the fan-out's glob diagnostic sums every index it swept.
    let mut counts = crate::service::grep::GrepScanCounts::default();
    for id in std::mem::take(&mut unread.listed) {
        if matches.len() >= req.max_results {
            break;
        }
        if let Some(handle) = state.registry.get(&id) {
            // #10534: each swept index records the read.
            super::query_stamp::record_query_stamp(state, &id).await;
            // #6581: same rule, one state over — a migrating index contributes
            // no files, and this flat response has no per-index field to say so.
            if let Some((status, body)) = super::degraded::migration_refusal(&id.0, &handle).await {
                return Err((status, body.0));
            }
            // #5917: one unreadable corpus makes the whole fan-out incomplete,
            // and a global grep has no per-index field to say so. Refuse rather
            // than return the other indexes' matches as the complete answer.
            counts.add(
                grep_one_index(&handle, &compiled, &mut matches, req.max_results)
                    .await
                    .map_err(|e| {
                        let (status, body) = corpus_backed_read_error(&id.0, &e);
                        (status, body.0)
                    })?,
            );
        } else {
            unread.gone(state, id);
        }
    }
    let truncated = matches.len() >= req.max_results;
    tracing::info!(
        matches = matches.len(),
        truncated = truncated,
        glob_matched_files = counts.glob_matched_files,
        latency_ms = started.elapsed().as_millis() as u64,
        "grep_global"
    );
    let total = matches.len();
    Ok(GlobalGrepReply {
        response: crate::service::grep::GrepResponse {
            matches,
            total,
            truncated,
            // #7674: same diagnostic on the fan-out — a glob that selected no file
            // in ANY index reads identically to a pattern that is simply absent.
            meta: compiled.glob_meta(counts),
        },
        cold_indexes_skipped: unread.skipped(),
    })
}

/// Query params for `GET /indexes/{id}/call_chain` (issue #76).
///
/// Why: HTTP callers (and the MCP `get_call_chain` tool that proxies through
/// the daemon) need to specify an entry point and traversal options without
/// posting a JSON body.
/// What: mirrors the `get_call_chain` MCP tool args.
/// Test: `call_chain_over_the_socket_reports_a_kg_disabled_index_as_unavailable`.
#[derive(Debug, Deserialize)]
pub(crate) struct CallChainParams {
    pub(crate) entry_point: String,
    pub(crate) direction: Option<String>,
    pub(crate) max_depth: Option<u32>,
    pub(crate) include_source: Option<bool>,
}

/// The report `GET /indexes/{id}/call_chain` renders, without the transport
/// (#6285 slice 2).
///
/// Why: `search.call_chain` answers the same question over the socket. The
/// route's value is the rendered text, and the three refusal classes it
/// distinguishes — invalid params, unknown index, KG disabled — are what a
/// caller branches on, so both transports must derive them from one body.
/// What: the former `call_chain_handler`'s whole body up to the response. The
/// result is the plain-text report; the socket returns it as a JSON string.
/// Test: `call_chain_over_the_socket_matches_the_http_body`,
/// `call_chain_over_the_socket_reports_a_kg_disabled_index_as_unavailable`.
pub(crate) async fn call_chain_report(
    state: &Arc<SearchAppState>,
    id: &str,
    params: CallChainParams,
) -> Result<String, (StatusCode, serde_json::Value)> {
    use crate::service::call_chain::{render_call_chain, CallChainRequest};

    let req = CallChainRequest {
        index_id: id.to_string(),
        entry_point: params.entry_point,
        direction: params.direction,
        max_depth: params.max_depth,
        include_source: params.include_source,
    };
    let validated = req.validate().map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            serde_json::json!({ "error": e.to_string() }),
        )
    })?;

    let index_id = IndexId::new(id);
    // #14545: a parked index is a retryable 503, not an unknown one.
    let handle = state.registry.get(&index_id).ok_or_else(|| {
        let (status, body) = super::degraded::residency_miss_response(&state.cold_store, &index_id);
        (status, body.0)
    })?;

    // Issue #313: skip_kg indexes have no symbol graph — return a structured
    // 503 so callers can distinguish "KG disabled" from "no symbols found".
    if handle.skip_kg {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            serde_json::json!({
                "error": "kg_unavailable",
                "reason": "skipped_by_config",
                "index": index_id.0,
            }),
        ));
    }

    // #6581: the entry point is resolved against a chunk snapshot and a symbol
    // graph M005 has emptied, so a real symbol renders as `404 entry point not
    // found` — the exact disguise #5917 fixed one state over, and the graph is
    // empty until M005's Step 6 rebuild even after the corpus refills.
    if let Some((status, body)) = super::degraded::migration_refusal(&index_id.0, &handle).await {
        return Err((status, body.0));
    }

    // #8959: the flush may run a full rebuild that persists to redb, so it
    // holds the #3049 teardown read guard, as the graph-refresh ticker does.
    let teardown_guard = crate::service::reindex::acquire_index_teardown_read(&index_id).await;
    let (graph, chunks) = {
        let indexer = handle.indexer.read().await;
        // #8959: a call chain reads its own writes; pending ones are flushed.
        let graph = indexer.fresh_symbol_graph().await;
        // #5917: the entry point is resolved against this snapshot, so an
        // unreadable corpus rendered as `404 entry point not found` — a real
        // symbol reported nonexistent, which reads as an answer about the code.
        let chunks = indexer.raw_chunks_snapshot().await.map_err(|e| {
            let (status, body) = corpus_backed_read_error(&index_id.0, &e);
            (status, body.0)
        })?;
        (graph, chunks)
    };
    drop(teardown_guard);

    render_call_chain(&validated, graph.as_ref(), &chunks)
        .map_err(|e| (StatusCode::NOT_FOUND, serde_json::json!({ "error": e })))
}
