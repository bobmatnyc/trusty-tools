//! Loud-degradation responses: the one place a "this index cannot answer what
//! you asked" verdict is rendered (#4087, #5061, #5068).
//!
//! Why: a registered index can be unable to serve a request for three
//! structurally different reasons, and each one used to be reported as
//! something a caller could not act on — an empty `200`, a bare `503` with no
//! body, or BM25 results standing in for semantic ones. The common defect is
//! that the daemon answered as if it had succeeded. Every response here exists
//! to make one of those states distinguishable:
//!
//! | State | Verdict | Retryable |
//! |---|---|---|
//! | durable corpus failed to open (#4087) | `503 index_corpus_unavailable` | per #4333 classification |
//! | durable corpus failed to read (#6043, #5917) | `503 index_corpus_unavailable` | yes |
//! | registered but not resident (#5061) | `503 index_not_resident` | yes — `search` reloads it |
//! | restore permanently failed (#5061) | `503 index_restore_failed` | no — operator action |
//! | not registered anywhere | `404 unknown index` | no |
//! | vector lane off by config (#5068, #13424) | `503 vector_unavailable` | no |
//! | vector lane not built yet (#5068) | `503 vector_unavailable` | yes |
//! | contribution stored, not merged (#5505) | `503 contrib_not_merged` | yes |
//! | corpus mid-rebuild by a migration (#6581) | `503 index_migration_in_progress` | yes |
//! | reindex against a write-quarantined index (#8105) | `409 index_write_quarantined` | no — restart |
//!
//! Centralising them means `search`, `index_status`, `chunks`, and `grep` can
//! never drift into reporting the same daemon state three different ways —
//! which is exactly how #5061's "status says 404, search says 503" asymmetry
//! arose.
//!
//! What: [`corpus_failure_response`] renders the #4087 body and
//! [`corpus_read_failure_response`] the #6043/#5917 one; [`is_corpus_failed`]
//! is the cheap predicate the global fan-out uses to exclude — and then COUNT —
//! an unserviceable index; [`residency_miss_response`] renders the #5061
//! not-resident / restore-failed / unknown triple; [`vector_lane_unavailable`]
//! renders the #5068 semantic-against-a-vector-less-index verdict;
//! [`contrib_not_merged_response`] renders the #5505 stored-but-not-queryable
//! contributed-graph verdict; [`write_quarantine_refusal`] renders the #8105
//! reindex refusal.
//!
//! Test: `service::server::tests_4087` covers [`corpus_failure_response`];
//! `residency_miss_is_404_only_when_absent_everywhere`,
//! `cold_parked_status_503_body_names_search_as_the_restore_path`,
//! `restore_failed_status_503_body_is_not_retryable`, and
//! `search_residency_bodies_match_the_shared_contract` cover
//! [`residency_miss_response`];
//! `semantic_stage_on_skip_vector_index_is_503_not_degraded_200` and
//! `semantic_stage_before_embed_completes_is_503_retryable` cover
//! [`vector_lane_unavailable`].

use axum::http::StatusCode;
use axum::Json;

use crate::core::indexer::CorpusReadUnavailable;
use crate::core::registry::{IndexHandle, IndexId, IndexStages, StageStatus};
use crate::core::vector_off::vector_off_remedy;
use crate::service::lazy_loader::ColdIndexStore;

/// `true` when this index's durable corpus failed to open, so any search
/// against it can only return an empty result set (#4087).
///
/// Why: the fan-out needs a predicate, not a response body, and must not pay
/// for JSON construction per index.
/// What: takes the indexer read lock briefly and reads the quarantine flag.
/// Test: `global_search_excludes_and_counts_corpus_failed_indexes`.
pub(super) async fn is_corpus_failed(handle: &IndexHandle) -> bool {
    handle.indexer.read().await.corpus_open_failed
}

/// Build the 503 response for a query against a corpus-failed index (#4087).
///
/// Why: returning `200 []` told the caller its query simply had no matches.
/// A 503 with a named error code forces the caller (trusty-review, the MCP
/// tools, a human) to treat it as the outage it is. 503 rather than 500
/// because the state is recoverable by construction: a successful
/// `CorpusStore::open` lifts it (`clear_corpus_open_failure`), and for the
/// transient failure kinds (#4333) that can happen on the very next restart
/// with no operator action at all.
/// What: `None` when the index is healthy — the caller proceeds normally.
/// `Some((503, body))` otherwise, carrying the #4333 classification so the
/// caller learns whether to retry or to escalate. The body deliberately
/// repeats the classified reason verbatim rather than paraphrasing it, so a
/// consumer never sees a rebuild instruction for a transient timeout.
/// Test: `search_against_corpus_failed_index_returns_503_not_empty_200`.
pub(super) async fn corpus_failure_response(
    index_id: &str,
    handle: &IndexHandle,
) -> Option<(StatusCode, Json<serde_json::Value>)> {
    let indexer = handle.indexer.read().await;
    if !indexer.corpus_open_failed {
        return None;
    }
    let kind = indexer.corpus_open_failure;
    drop(indexer);

    let (failure_kind, transient, reason) = match kind {
        Some(k) => (k.label(), k.is_transient(), k.stage_reason()),
        // Defensive: the flag is set in lockstep with the kind, so this arm
        // is unreachable in practice. Report the flag rather than inventing a
        // classification — an unknown cause must never be called corruption.
        None => (
            "unclassified",
            false,
            "durable corpus is unavailable and the cause was not classified",
        ),
    };

    Some((
        StatusCode::SERVICE_UNAVAILABLE,
        Json(serde_json::json!({
            "error": "index_corpus_unavailable",
            "index_id": index_id,
            "failure_kind": failure_kind,
            "transient": transient,
            // #5917: `retryable` is the field the index-scoped contract says is
            // present on EVERY body, and this producer omitted it while the
            // read-failure producer below sent only it. Two bodies under one
            // error code disagreeing about which field carries the split is
            // what a relay (`mcp::tools::unavailable`) cannot paper over.
            "retryable": transient,
            "message": format!(
                "index '{index_id}' cannot be searched: its durable corpus failed to open, \
                 so every query would return an empty result set indistinguishable from \
                 'no matches' (issue #4087). {reason}"
            ),
        })),
    ))
}

/// Build the 409 for a reindex requested against a write-quarantined index
/// (#8105).
///
/// Why: such a reindex used to answer `queued: true`, walk and embed the whole
/// tree, and then have every durable write refused by the #4226 guard. The
/// index kept `chunk_count: null` and a caller polling for completion waited
/// forever. Only a successful `CorpusStore::open` lifts the quarantine.
/// What: the caller first gives a transiently quarantined index one in-process
/// re-open attempt under its teardown guard (#8958); a success lifts the
/// quarantine and the reindex proceeds, re-writing the redb. `None` when
/// [`crate::core::indexer::CodeIndexer::is_write_quarantined`] is then false,
/// and the caller queues the reindex. Otherwise `409 index_write_quarantined`
/// with `queued: false`, the #4333 `failure_kind`, `retryable` true only for a
/// transient kind (the open is retried, #8085), and a `message` naming the
/// quarantine, its classified reason, and the daemon restart that also clears it.
/// Test: `reindex_of_a_write_quarantined_index_is_refused_with_409`,
/// `reindex_of_a_healthy_index_is_still_queued`,
/// `a_reindex_after_the_holder_releases_reattaches_the_corpus`.
pub(super) async fn write_quarantine_refusal(
    index_id: &str,
    handle: &std::sync::Arc<IndexHandle>,
) -> Option<(StatusCode, serde_json::Value)> {
    let indexer = handle.indexer.read().await;
    if !indexer.is_write_quarantined() {
        return None;
    }
    let kind = indexer.corpus_open_failure;
    drop(indexer);

    // The kind is written with the flag, so `None` is unreachable; report the
    // flag rather than invent a cause, as `corpus_failure_response` does.
    // #8085: a transient kind is re-opened in process, so a retry can succeed.
    let transient = kind.is_some_and(|k| k.is_transient());
    let retry = if transient {
        "The daemon re-attempts the open in the background and on every reindex \
         request, so retry once the other opener releases the file; to clear it now, \
         restart the daemon."
    } else {
        "Retrying the request does not clear the quarantine; restart the daemon, \
         which re-opens the corpus and lifts it on success."
    };
    let (failure_kind, reason) = match kind {
        Some(k) => (k.label(), k.stage_reason()),
        None => (
            "unclassified",
            "durable corpus is unavailable and the cause was not classified",
        ),
    };
    Some((
        StatusCode::CONFLICT,
        serde_json::json!({
            "error": "index_write_quarantined",
            "index_id": index_id,
            "failure_kind": failure_kind,
            "retryable": transient,
            "queued": false,
            "message": format!(
                "index '{index_id}' is write-quarantined: its durable corpus failed to open, \
                 so a reindex could persist nothing and was not queued (issue #8105). \
                 {retry} {reason}"
            ),
        }),
    ))
}

/// Build the 503 for a request whose durable corpus READ failed (#6043, #5917).
///
/// Why: [`corpus_failure_response`] above covers a corpus that fails to OPEN,
/// which quarantines the index at that point. A corpus that opens and then goes
/// bad — redb's "Previous I/O error occurred" state, which fails every later
/// read for the process's lifetime — passes that guard, and every reader used to
/// absorb the failure into an empty answer: chunk enumeration exported zero of
/// an index's 50,929 rows at HTTP 200 (#6043), and search returned `results: []`
/// beside `bm25_lane_degraded: true` for an index holding 85,269 chunks
/// (#5917). Reusing the error code keeps one name for "the durable corpus
/// cannot answer", whichever stage broke; the field set is identical to the
/// open-failure body above so a caller branches on the same keys either way.
/// What: 503 with `retryable: true` and `failure_kind: "read_failed"` — a read
/// that failed can succeed after a rehydrate commits, and redb's error state
/// clears on daemon restart, so waiting is a real remedy rather than a lie.
/// Test: `search_over_an_unreadable_corpus_returns_503_naming_the_index` in
/// `service::server::tests_search`; the enumeration paths reach it via
/// `service::server::files`.
/// Render `err` as the shared 503 when — and only when — it is a durable-corpus
/// read failure (#5917).
///
/// Why: `search`, `grep`, `call_chain`, and chunk enumeration all reach the
/// same fault through different call stacks, and each one used to render it as
/// something else: `500 internal search error`, `200 {matches: [], total: 0}`,
/// and `404 entry point not found` for a symbol that exists. One downcast in
/// one place is what keeps the four reporting it identically.
/// What: `Some((503, body))` for a [`CorpusReadUnavailable`], `None` for any
/// other error — the caller then applies its own default mapping.
/// Test: `grep_over_an_unreadable_corpus_returns_503_naming_the_index`,
/// `call_chain_over_an_unreadable_corpus_is_503_not_404`.
pub(super) fn corpus_read_failure_from(
    err: &anyhow::Error,
) -> Option<(StatusCode, Json<serde_json::Value>)> {
    let unavailable = err.downcast_ref::<CorpusReadUnavailable>()?;
    Some(corpus_read_failure_response(
        &unavailable.index_id,
        &err.to_string(),
    ))
}

/// Render `err` as a 503 when it is the migration-in-progress refusal (#6581).
///
/// Why: M005 empties the corpus for the length of its re-chunk, so a query
/// landing there must be told "not yet" rather than handed an empty result set
/// it cannot distinguish from a genuine miss. Same shape as
/// [`corpus_read_failure_from`], which solves the same reporting problem for a
/// corpus that cannot be read at all.
/// What: `Some((503, body))` for an `IndexMigrationInProgress`, `None`
/// otherwise. `retryable` is always `true` — the window always closes.
/// Test: `a_search_during_the_migration_window_is_refused_not_empty`.
pub(super) fn migration_in_progress_from(
    err: &anyhow::Error,
) -> Option<(StatusCode, Json<serde_json::Value>)> {
    let migrating = err.downcast_ref::<crate::core::indexer::IndexMigrationInProgress>()?;
    Some((
        StatusCode::SERVICE_UNAVAILABLE,
        Json(serde_json::json!({
            "error": "index_migration_in_progress",
            "index_id": migrating.index_id,
            "failure_kind": "migrating",
            "transient": true,
            "retryable": true,
            "message": err.to_string(),
        })),
    ))
}

/// Refuse a request against an index whose corpus a migration is rebuilding
/// (#6581).
///
/// Why: `CodeIndexer::search_with_drops` raises `IndexMigrationInProgress` from
/// inside the index, but the corpus- and graph-backed HANDLERS never go through
/// it — they read the corpus or the symbol graph directly. So during M005's
/// window `call_chain` answered `404 entry point not found` for a symbol that
/// exists, `/chunks` reported a mid-rebuild page as the whole corpus (`total`
/// included), `grep` reported `{matches: [], total: 0}`, KG-neighbors answered
/// `count: 0`, and graph ingest rebuilt the serving graph on top of M005's own
/// Step 6 rebuild and returned totals read from an emptied corpus. Every one of
/// those is an answer about the caller's code for a state that is about the
/// daemon — the same defect this module exists to prevent, arriving by a route
/// the search-path guard does not cover.
/// What: `Some((503, body))` while the flag is up, built from the SAME typed
/// error and the same producer [`migration_in_progress_from`] renders for
/// search, so a caller branches on one shape whichever surface it hit. `None`
/// otherwise — the caller proceeds.
///
/// This is a "do not START" guard, not mutual exclusion: the flag can be raised
/// the instant after it reads `false`. Excluding a reader outright would need
/// the teardown lock's EXCLUSIVE side, which M005 cannot take — it holds the
/// shared side for its whole run (#3049). The window is seconds to minutes wide
/// and this closes all of it but the last instruction, which is the same bargain
/// `search_with_drops` already makes.
/// Test: `service::server::tests_corpus_read_5917::chunks_during_a_migration_is_503_not_a_partial_page`
/// and its four siblings there.
pub(super) async fn migration_refusal(
    index_id: &str,
    handle: &IndexHandle,
) -> Option<(StatusCode, Json<serde_json::Value>)> {
    if !handle.indexer.read().await.is_migrating() {
        return None;
    }
    migration_in_progress_from(&anyhow::Error::new(
        crate::core::indexer::IndexMigrationInProgress {
            index_id: index_id.to_string(),
        },
    ))
}

/// The corpus-read refusal for a graph a failed load left unloaded (#5917).
pub(super) fn graph_not_loaded_response(index_id: &str) -> (StatusCode, Json<serde_json::Value>) {
    let detail = format!(
        "index '{index_id}': the symbol graph is not loaded yet after a failed \
         corpus load (#5917); retry"
    );
    corpus_read_failure_response(index_id, &detail)
}

pub(super) fn corpus_read_failure_response(
    index_id: &str,
    detail: &str,
) -> (StatusCode, Json<serde_json::Value>) {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(serde_json::json!({
            "error": "index_corpus_unavailable",
            "index_id": index_id,
            "failure_kind": "read_failed",
            "transient": true,
            "retryable": true,
            "message": detail,
        })),
    )
}

/// Resolve a hot-registry miss into the one verdict that describes it (#5061).
///
/// Why: `index_status`, `chunks`, and `grep` each grew their own version of
/// this three-way check, and two of them returned a bare `StatusCode` — an MCP
/// caller saw `returned 503 Service Unavailable: ` with empty text and had
/// nothing to branch on. Worse, the three disagreed with `search_report`,
/// which reloads a cold-parked index transparently. A caller polling `status`
/// therefore saw a permanent-looking 503 for an index a plain `search` would
/// have restored on the spot. One builder means the four endpoints report the
/// same daemon state the same way, and the retryable case names the endpoint
/// that actually fixes it.
///
/// What: checks the failed set FIRST (a permanently-failed restore never clears
/// on its own, so "retry later" would be a lie for it), then the cold store,
/// then falls through to 404. `restore_via` on the not-resident arm names
/// `POST /indexes/{id}/search`: it is how a caller un-sticks the 503 without
/// waiting for a sweep that may never come. Its `message` names the rule that
/// parked the index (#14256) and says to retry.
/// Since #5349 the two write endpoints drive `get_or_load_index` too, so an
/// endpoint that CAN load only ever reaches
/// the failed or unknown arm here — never the not-resident one.
///
/// Callers MUST have already missed the hot registry — this never checks it.
/// Test: `residency_miss_is_404_only_when_absent_everywhere`,
/// `cold_parked_status_503_body_names_search_as_the_restore_path`,
/// `a_cap_parked_index_status_names_the_resident_cap_and_says_retry`,
/// `a_boot_parked_index_status_names_the_boot_rule_and_says_retry`.
pub(super) fn residency_miss_response(
    cold_store: &ColdIndexStore,
    index_id: &IndexId,
) -> (StatusCode, Json<serde_json::Value>) {
    let id = &index_id.0;
    // #5061: failed-before-cold, matching `search_report`'s precedence — an id
    // can sit in BOTH sets (nothing clears `failed_entries`, and re-registering
    // re-adds to `entries`).
    if cold_store.is_failed(index_id) {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({
                "error": "index_restore_failed",
                "index_id": id,
                "retryable": false,
                "message": format!(
                    "index '{id}' previously failed to restore (blocked volume or missing \
                     root_path) — restart the daemon or re-register to retry"
                ),
            })),
        );
    }
    if let Some(reason) = cold_store.park_reason(index_id) {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({
                "error": "index_not_resident",
                "index_id": id,
                "retryable": true,
                // #5061: this endpoint cannot reload the index itself; `search`
                // can, so name it rather than leaving the caller to poll a 503
                // that nothing else will clear.
                "restore_via": format!("POST /indexes/{id}/search"),
                "message": format!(
                    "index '{id}' is registered and built but is not currently resident: \
                     {}. It was NOT lost: search it to reload it, then retry this request.",
                    reason.describe()
                ),
            })),
        );
    }
    (
        StatusCode::NOT_FOUND,
        Json(serde_json::json!({
            "error": format!("unknown index: {id}"),
            "index_id": id,
        })),
    )
}

/// Verdict for a search that PINNED the semantic lane on an index whose vector
/// lane cannot answer it (#5068).
///
/// Why: `stage: semantic` against a `skip_vector` index returned `HTTP 200`
/// carrying BM25 rows. The caller asked for meaning-based retrieval, got
/// literal-text retrieval, and had no field to tell them apart — the only
/// signal was `search_capabilities` omitting `vector`, which reads as an
/// absence rather than an answer. This matters more since #5060 made worktree
/// indexes `skip_vector` by default, so the degraded path is now the common
/// one. `search_kg` already returns `503 kg_unavailable` for a `skip_kg` index;
/// this is that precedent applied to the lane next door.
///
/// What: `None` when the vector lane can serve the query — the caller proceeds.
/// `Some((503, body))` otherwise, with `reason` separating the two states that
/// look identical from outside: `skipped_by_config` is permanent for this
/// index's current configuration (`skip_vector` or `lexical_only`; `message`
/// names the way out of the one that applies), while `stage_not_ready` clears
/// on its own once the embed pass finishes. The split is
/// [`crate::core::vector_off::vector_off_remedy`].
/// `retryable` carries the same split as a bool so a caller never has to parse
/// the reason string.
///
/// Only call this when the caller EXPLICITLY pinned the semantic stage. An
/// unpinned hybrid query legitimately degrades to whatever lanes are ready —
/// that case is reported additively via `meta.vector_unavailable`, not as an
/// error.
/// Test: `semantic_stage_on_skip_vector_index_is_503_not_degraded_200`,
/// `semantic_stage_before_embed_completes_is_503_retryable`,
/// `a_semantic_query_on_a_lexical_only_index_is_not_retryable`,
/// `a_lane_that_can_still_become_ready_stays_retryable`.
pub(super) fn vector_lane_unavailable(
    index_id: &str,
    handle: &IndexHandle,
    stages: &IndexStages,
) -> Option<(StatusCode, Json<serde_json::Value>)> {
    let semantic = stages.semantic.status;
    // #13424: `lexical_only` leaves vectors out for good, like `skip_vector`.
    let off = vector_off_remedy(handle.lexical_only, handle.skip_vector, semantic);
    let (reason, retryable, remedy) = if let Some(remedy) = off {
        ("skipped_by_config", false, remedy)
    } else if semantic == StageStatus::Ready {
        return None;
    } else {
        (
            "stage_not_ready",
            true,
            "the embed pass for this index has not completed — retry once \
             GET /indexes/{id}/status reports \"vector\" in search_capabilities",
        )
    };
    Some((
        StatusCode::SERVICE_UNAVAILABLE,
        Json(serde_json::json!({
            "error": "vector_unavailable",
            "reason": reason,
            "index_id": index_id,
            "retryable": retryable,
            "stages": stages,
            "message": format!(
                "index '{index_id}' cannot serve a semantic search: its vector lane is \
                 unavailable ({reason}). Returning lexical results here would answer a \
                 different question than the one asked (issue #5068). {remedy}"
            ),
        })),
    ))
}

/// `503 vector_unavailable` for a pinned semantic query whose embed failed (#8348).
///
/// Why: the embed failure used to reach the caller as `500 internal search
/// error`. The index is intact and the condition clears once the embedder
/// recovers, so it is the retryable member of the #5068 `vector_unavailable`
/// family, not an internal error.
/// What: downcasts to `EmbedderUnavailable`; `None` for any other error.
/// Test: `a_pinned_semantic_query_with_a_failed_embed_is_503_not_500`.
pub(super) fn embedder_unavailable_from(
    e: &anyhow::Error,
) -> Option<(StatusCode, Json<serde_json::Value>)> {
    let fault = e.downcast_ref::<crate::core::indexer::EmbedderUnavailable>()?;
    Some((
        StatusCode::SERVICE_UNAVAILABLE,
        Json(serde_json::json!({
            "error": "vector_unavailable",
            "reason": "embedder_unavailable",
            "index_id": fault.index_id,
            "retryable": true,
            "message": fault.to_string(),
        })),
    ))
}

/// The 503 for a semantic query whose vector lane cannot run (#13406).
///
/// Why: the semantic stage is vector-only, so an embedder-mismatched index
/// (#10664), or one with no store, no query vector or no chunk vectors, cannot
/// answer it, and an empty `200` would read as "nothing matched".
/// What: `VectorLaneBlocked` → `503 vector_lane_blocked`, the body
/// `search_similar` answers, built from `gate`. `VectorLaneUnavailable` →
/// `503 vector_unavailable` with its `reason`, the #5068 family; `retryable`
/// is `true` only for `no_vectors`, which an embed pass fills. `None` for any
/// other error.
/// Test: `search_semantic_refuses_a_vector_blocked_index`,
/// `a_semantic_query_with_no_vector_store_is_503_not_an_empty_page`,
/// `a_semantic_query_with_no_query_vector_is_503_not_an_empty_page`,
/// `a_semantic_query_over_chunks_with_no_vectors_is_503_not_an_empty_page`.
pub(super) fn vector_lane_refusal_from(
    e: &anyhow::Error,
    gate: &crate::core::indexer::vector_gate::VectorGate,
) -> Option<(StatusCode, Json<serde_json::Value>)> {
    if let Some(fault) = e.downcast_ref::<crate::core::indexer::VectorLaneUnavailable>() {
        // #13424: no_vector_store / no_query_vector are config states; a retry never clears them.
        let retryable = fault.reason == "no_vectors";
        return Some((
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({
                "error": "vector_unavailable",
                "reason": fault.reason,
                "index_id": fault.index_id,
                "retryable": retryable,
                "message": fault.to_string(),
            })),
        ));
    }
    let fault = e.downcast_ref::<crate::core::indexer::VectorLaneBlocked>()?;
    let (status, body) =
        super::routing::vector_lane_blocked(&fault.index_id, gate, "a semantic search");
    Some((status, Json(body)))
}

/// Verdict for an ingest whose contribution is durable but not yet merged into
/// the serving graph (#5505).
///
/// Why: `POST /indexes/{id}/graph` answered `200` with `replaced: true` and
/// post-merge graph totals whenever the merge failed — totals that excluded the
/// contribution just ingested. The caller was told its ingest succeeded while
/// every query against it returned incomplete results. A `200` carrying a
/// `degraded` field would not fix that: existing callers branch on the status,
/// so the failure would stay invisible to exactly the clients the endpoint
/// misled.
///
/// What: `503`, matching the rest of this module's "registered, but cannot
/// serve what you asked" family. `persisted: true` is the load-bearing field —
/// the data is NOT lost, so a caller must not respond by re-deriving it.
///
/// `retryable` is EARNED, not assumed. One unreadable `kg_contrib` row fails
/// the whole load, so when the blocker is a DIFFERENT producer's row, retrying
/// this ingest fails identically forever — telling that caller to retry would
/// send it into an unbounded loop (#5505). So: retryable when no single row is
/// implicated (a table-level fault or a lost worker can clear on the next
/// attempt), or when the blocker is this producer's own row, which a re-send
/// replaces outright. Otherwise `false`, with `blocking_producer` naming the
/// row an operator must re-send or delete.
/// Test: `ingest_reports_503_when_the_contributed_overlay_cannot_be_merged`
/// and `an_unmerged_contribution_is_refused_identically_and_stays_unqueryable` — the
/// not-retryable-when-the-blocker-is-another-producer's-row verdict is
/// asserted inside the first of these two.
pub(super) fn contrib_not_merged_response(
    index_id: &str,
    producer: &str,
    replaced: bool,
    reason: &str,
    blocking_producer: Option<&str>,
) -> (StatusCode, Json<serde_json::Value>) {
    let retryable = blocking_producer.is_none_or(|blocker| blocker == producer);
    let remedy = match blocking_producer {
        Some(blocker) if blocker != producer => format!(
            "Retrying this ingest will NOT help: the blocker is producer '{blocker}'s stored \
             row, which this ingest never touches. Re-ingest '{blocker}' with a valid \
             document to replace that row."
        ),
        Some(_) => "Re-send this document: ingest is replace-per-producer, so it overwrites \
             the unreadable row."
            .to_string(),
        None => "No single stored row is implicated. Retry the ingest, or reindex the index."
            .to_string(),
    };
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(serde_json::json!({
            "error": "contrib_not_merged",
            "index_id": index_id,
            "producer": producer,
            "retryable": retryable,
            "persisted": true,
            "replaced": replaced,
            "reason": reason,
            "blocking_producer": blocking_producer,
            "message": format!(
                "producer '{producer}' contribution was stored durably in index \
                 '{index_id}' but could not be merged into the serving graph, so it is \
                 not queryable yet ({reason}). {remedy} The stored contribution is not \
                 lost (issue #5505)."
            ),
        })),
    )
}
