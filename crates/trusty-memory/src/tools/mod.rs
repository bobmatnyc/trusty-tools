//! MCP tool surface for trusty-memory.
//!
//! Why: Concentrates the public tool contract in one file so changes are
//! auditable and the MCP schema stays in sync with the implementation.
//! What: Defines `MemoryMcpServer`, `tool_definitions()` (the MCP
//! `tools/list` payload), and the in-process tool dispatcher wired to the
//! real `PalaceRegistry` + retrieval / KG APIs.
//! Test: `cargo test -p trusty-memory-mcp` validates the schema and dispatch.
//!
//! #9269: the `*_definitions` schema modules (and the `byte_cap` table the
//! schema reads) build under `mcp-schema`; the handlers and the dispatcher
//! build under `server` only.
//!
//! Tools exposed:
//! - `memory_remember(palace, text, room?, tags?)` -> drawer_id
//! - `memory_recall(palace, query, top_k?)`        -> Vec<Drawer> (L0+L1+L2)
//! - `memory_recall_deep(palace, query, top_k?)`   -> Vec<Drawer> (L3 deep)
//! - `memory_list(palace, room?, tag?, limit?)`    -> Vec<Drawer>
//! - `memory_forget(palace, drawer_id)`            -> status: deleted|not_found
//! - `palace_create(name, description?)`           -> PalaceId
//! - `palace_list()`                                -> Vec<PalaceId>
//! - `palace_info(palace)`                          -> palace metadata + stats
//! - `room_list(palace)`                            -> Vec<RoomSummary>
//! - `room_create(palace, label, description?)`     -> room_id (idempotent)
//! - `room_rename(palace, room, new_label)`         -> renamed room
//! - `kg_assert(palace, subject, predicate, object, confidence?, provenance?)` -> ()
//! - `kg_retract_triple(palace, subject, predicate, object)` -> closed count
//! - `kg_query(palace, subject)`                    -> Vec<Triple>
//! - `kg_list_subjects(palace, limit?, with_counts?)` -> subjects (#4776)
//! - `wing_list(palace)`                            -> Vec<WingSummary>
//! - `wing_create(palace, label)`                   -> wing_id (idempotent)
//! - `wing_rename(palace, wing, new_label)`         -> WingSummary

// #9282: the `palace_backup` schema and its handler.
pub mod backup_definitions;
#[cfg(feature = "server")]
pub mod bm25;
// #7493: the serialized-response byte ceiling every result-returning tool
// folds to, applied once in `dispatch_tool`.
mod byte_cap;
mod chat_assets;
pub mod chat_definitions;
// #9269: the `console_metrics` descriptor, beside the other schemas.
#[cfg(feature = "server")]
pub mod chat_ops;
pub mod console_metrics_definitions;
pub mod definitions;
#[cfg(feature = "server")]
pub mod dream_ops;
// #5000 / #4786: answer "is this findable?" per id and per estate.
#[cfg(feature = "server")]
pub mod embed_audit;
pub mod embed_audit_definitions;
// #12271: `palace_reembed`'s identity block and forced mode; its only caller
// is `palace_ops`, so it builds under `server` too.
#[cfg(feature = "server")]
mod embedder_identity;
// #10094: the `palace_migrate` schema; its handler is `palace_migrate`.
#[cfg(feature = "server")]
pub mod helpers;
#[cfg(feature = "server")]
pub mod kg_ops;
#[cfg(feature = "server")]
pub mod memory_ops;
pub mod migrate_definitions;
// #6318: the no-palace fallback every palace-scoped READ tool shares.
#[cfg(feature = "server")]
pub mod palace_backup;
#[cfg(feature = "server")]
pub mod palace_index;
#[cfg(feature = "server")]
pub(crate) mod palace_migrate;
#[cfg(feature = "server")]
pub mod palace_ops;
// Owner ruling 2026-09-14: the recall read family, split out of `memory_ops`
// at the 500-SLOC cap, plus the projection that shapes what a hit shows.
// #9881: which served recall hits record an access, per owning palace.
#[cfg(feature = "server")]
pub(crate) mod recall_access;
// #11255: the single-palace recall's bounded, off-worker palace open.
#[cfg(feature = "server")]
pub mod recall_open;
// #11613: every per-palace tool's bounded open, ahead of its handler.
#[cfg(feature = "server")]
pub(crate) mod palace_gate;
// #14232: exact matches in the final cut of every recall tool.
#[cfg(feature = "server")]
pub(crate) mod recall_exact;
#[cfg(feature = "server")]
pub mod recall_ops;
// mm-T0r: the recall-widen verdict's look at the lanes past the `top_k` cut.
#[cfg(feature = "server")]
pub mod recall_projection;
#[cfg(feature = "server")]
pub(crate) mod recall_widen_probe;
// #8246 / #9143: stale-snapshot demotion and the user-scope rulings leg.
#[cfg(feature = "server")]
pub(crate) mod recall_rank;
#[cfg(feature = "server")]
pub mod recall_rulings;
// #9421: `superseded_by` demotion, read from the palace KG.
#[cfg(feature = "server")]
pub(crate) mod recall_supersede;
// #10609 (ADR-0074): default exclusion of superseded drawers, and its opt-in.
// Server-gated like `recall_supersede`, whose types it consumes.
#[cfg(feature = "server")]
pub(crate) mod recall_supersede_view;
// #9143 AC2: the rank floor that keeps an answering ruling inside `top_k`.
#[cfg(feature = "server")]
pub(crate) mod recall_rulings_floor;
pub mod room_definitions;
#[cfg(feature = "server")]
pub mod room_ops;
pub mod task_definitions;
#[cfg(feature = "server")]
pub mod task_ops;
// ADR-0027 T9 (#4809): the wing surface ships WITH the wing entity — a level
// nobody reads is the defect the ADR exists to correct.
pub mod wing_definitions;
#[cfg(feature = "server")]
pub mod wing_ops;
// #9144 / #9390: write-tool properties spliced in for the recursion limit.
mod write_property_definitions;

// Re-export the public + cross-module surface so external call sites
// (`crate::tools::X`) and the `super::*` glob in `tools::tests` keep
// resolving exactly as they did against the former monolithic module.
#[cfg(feature = "server")]
pub use bm25::{BM25_INDEX_QUEUE_CAPACITY, Bm25IndexRequest, spawn_bm25_index_worker};
pub use definitions::{MemoryMcpServer, tool_definitions, tool_definitions_with};
#[cfg(feature = "server")]
pub(crate) use helpers::{auto_extract_and_assert, room_label};

// Re-exports used only by the in-crate test module (`super::*`).
#[cfg(all(test, feature = "server"))]
pub(crate) use bm25::{bm25_hits_to_recall_results, bm25_index_enqueue};
#[cfg(all(test, feature = "server"))]
pub(crate) use helpers::{blocklist_gate, content_gate, dedup_gate, open_palace_handle};

#[cfg(feature = "server")]
use {
    crate::AppState,
    anyhow::Result,
    chat_ops::{
        handle_chat_session_add_turn, handle_chat_session_create, handle_chat_session_delete,
        handle_chat_session_get, handle_chat_session_list, handle_chat_session_recall,
        handle_chat_turn_append,
    },
    dream_ops::{handle_dream_consolidate_room, handle_palace_dream},
    kg_ops::{
        handle_add_alias, handle_discover_aliases, handle_get_prompt_context, handle_kg_assert,
        handle_kg_bootstrap, handle_kg_gaps, handle_kg_list_subjects, handle_kg_query,
        handle_kg_retract_triple, handle_list_prompt_facts, handle_remove_prompt_fact,
        handle_upgrade_tool,
    },
    memory_ops::{
        handle_memory_forget, handle_memory_list, handle_memory_note, handle_memory_remember,
        handle_memory_send_message,
    },
    palace_ops::{
        handle_palace_compact, handle_palace_create, handle_palace_delete, handle_palace_info,
        handle_palace_list, handle_palace_reembed, handle_palace_rename, handle_palace_unalias,
        handle_palace_update,
    },
    recall_ops::{handle_memory_recall, handle_memory_recall_all, handle_memory_recall_deep},
    room_ops::{handle_room_create, handle_room_list, handle_room_rename},
    serde_json::Value,
    task_ops::{handle_task_add, handle_task_complete, handle_task_list},
    wing_ops::{handle_wing_create, handle_wing_list, handle_wing_rename},
};

/// Dispatch a tool call by name to its real handler.
///
/// Why: Centralises the name → handler mapping; every handler now performs a
/// real read/write against the live `PalaceRegistry` instead of returning a
/// stub. After issue #227 the body is a thin router — every tool's logic
/// lives in its own `handle_*` function above so the dispatcher itself is
/// auditable at a glance.
/// What: Returns `Ok(Value)` on success, `Err` on unknown tool / bad args /
/// underlying failure.
/// Test: `dispatch_palace_create_persists`, `dispatch_remember_then_recall`,
/// `dispatch_kg_assert_then_query`, `dispatch_unknown_tool_errors`.
///
/// #7493: the serialized-response byte ceiling is enforced HERE, after the
/// handler and before the caller, so a result-returning tool cannot ship
/// unbounded by forgetting to fold its own body. [`byte_cap::apply`] is a
/// no-op for every uncapped tool; a measurement failure propagates as a tool
/// error rather than returning an unmeasured body.
///
/// mm-T0q: a `memory_recall` / `memory_recall_deep` the scope gate tagged
/// with a session (`scope::SCOPE_SESSION_ARG`) runs through
/// `scope::sequenced`, so its outcome — the palace-open gate, the handler and
/// the byte cap included — decides whether that session may widen. A miss
/// counts only when the vector lane was up at the start.
/// Test: `a_hit_touches_the_palace_and_opens_no_widen`,
/// `a_miss_on_an_empty_palace_opens_the_widen`.
#[cfg(feature = "server")]
pub async fn dispatch_tool(state: &AppState, name: &str, args: Value) -> Result<Value> {
    let session = matches!(name, "memory_recall" | "memory_recall_deep")
        .then(|| crate::scope::tagged_session(&args))
        .flatten();
    let Some(session) = session else {
        return dispatch_tool_body(state, name, args).await;
    };
    let lanes_ready = recall_ops::vector_lane_available(state);
    let recall = dispatch_tool_body(state, name, args);
    crate::scope::sequenced(&state.scope.sequence, &session, lanes_ready, recall).await
}

/// [`dispatch_tool`] without the recall sequencing: the palace gate, the
/// handler, the last-used stamp and the byte cap.
#[cfg(feature = "server")]
async fn dispatch_tool_body(state: &AppState, name: &str, args: Value) -> Result<Value> {
    // #6424: a successful recall, remember or note is what the console's Last
    // Used column means by "used". The args are cloned only for those four
    // tools, since the dispatch below consumes them.
    let stamp_args = USE_STAMPING_TOOLS.contains(&name).then(|| args.clone());
    // #7493: the fold reads `max_bytes`/`full` off the caller's arguments,
    // which the dispatch below also consumes.
    let cap_args = byte_cap::is_capped(name).then(|| args.clone());
    // #11613: a palace that cannot open in time answers -32007 before the
    // handler runs, so a refused write was never applied.
    palace_gate::gate(state, name, &args).await?;
    let result = dispatch_tool_inner(state, name, args).await;
    if let (Ok(_), Some(args)) = (&result, &stamp_args) {
        stamp_palace_use(state, args, name);
    }
    let mut value = result?;
    if let Some(args) = cap_args {
        byte_cap::apply(name, &args, &mut value)?;
    }
    Ok(value)
}

/// The tools whose success counts as using a palace (#6424).
///
/// Why: the column answers "when did anyone last put something in or take
/// something out of this palace". Housekeeping — `palace_info`, `console_metrics`,
/// the embed-audit sweeps that open every palace on disk — is not use, and
/// stamping on it would make every palace look equally fresh forever.
/// What: the read and write verbs a caller reaches for deliberately.
/// `memory_recall_all` is absent on purpose: it spans every palace, so it says
/// nothing about any one of them.
/// Test: `dispatch_remember_and_recall_stamp_last_used`,
/// `dispatch_palace_info_does_not_stamp_last_used` in `tools::tests`.
#[cfg(feature = "server")]
const USE_STAMPING_TOOLS: &[&str] = &[
    "memory_remember",
    "memory_note",
    "memory_recall",
    "memory_recall_deep",
];

/// Record the palace a just-completed tool call used (#6424).
///
/// Why: one place, so no handler can drift into its own cadence — the throttle
/// and its cost live in [`crate::palace_last_used`].
/// What: resolves the same palace id the handler resolved, follows a palace
/// alias to its target the way the handler's own open did, takes the data
/// directory off the already-resident handle via `peek` (no open, no eviction,
/// no I/O), and hands both to the throttled stamp. Every step is best-effort:
/// an unresolvable palace, a handle the registry has since evicted, or a failed
/// write all leave the column stale rather than fail the caller's operation,
/// which has already succeeded.
///
/// Dropping the alias step breaks the column outright (#6424 review), which is
/// why it is here. `resolve_palace` returns the caller's raw `palace` argument,
/// but
/// `PalaceRegistry::open_palace_bounded` registers the handle under
/// `resolve_palace_alias`'s CANONICAL id, and `peek` is a bare LRU lookup that
/// resolves nothing. Keying on the raw string therefore missed on every
/// alias-addressed call, and the column never advanced for as long as callers
/// used the alias.
/// Test: `dispatch_remember_and_recall_stamp_last_used`,
/// `an_alias_addressed_recall_stamps_the_canonical_palace`.
#[cfg(feature = "server")]
fn stamp_palace_use(state: &AppState, args: &Value, tool: &str) {
    let Ok(palace) = helpers::resolve_palace(state, args, tool) else {
        return;
    };
    // The same rule `PalaceRegistry::resolve_palace_alias` applies, from the
    // one place that owns it — a second spelling here is how the two drift.
    // #9544: the named helper for this rule, not an open-coded copy of it.
    let palace = trusty_common::palace_alias::canonical_palace_id(&state.data_root, &palace);
    let id = crate::engine::palace::PalaceId::new(&palace);
    let Some(data_dir) = state.registry.peek(&id).and_then(|h| h.data_dir.clone()) else {
        return;
    };
    crate::palace_last_used::stamp(
        &state.palace_last_used,
        &data_dir,
        &palace,
        crate::palace_last_used::now_unix(),
    );
}

/// The name -> handler match, unwrapped from [`dispatch_tool`]'s stamping.
#[cfg(feature = "server")]
async fn dispatch_tool_inner(state: &AppState, name: &str, args: Value) -> Result<Value> {
    match name {
        "memory_remember" => handle_memory_remember(state, args).await,
        "memory_note" => handle_memory_note(state, args).await,
        "memory_recall" => handle_memory_recall(state, args).await,
        "memory_recall_deep" => handle_memory_recall_deep(state, args).await,
        "palace_create" => handle_palace_create(state, args).await,
        "palace_list" => handle_palace_list(state, args).await,
        "palace_delete" => handle_palace_delete(state, args).await,
        "palace_update" => handle_palace_update(state, args).await,
        // #9544: move a palace to a new id; the old id keeps answering.
        "palace_rename" => handle_palace_rename(state, args).await,
        // #9282: a consistent backup of a live palace.
        "palace_backup" => palace_backup::handle_palace_backup(state, args).await,
        // #10094: `trusty-memory palace migrate` while the daemon runs.
        "palace_migrate" => palace_migrate::handle_palace_migrate(state, args).await,
        "kg_assert" => handle_kg_assert(state, args).await,
        // The inverse of `kg_assert`: closes one (subject, predicate, object)
        // and leaves the pair's other objects live.
        "kg_retract_triple" => handle_kg_retract_triple(state, args).await,
        "add_alias" => handle_add_alias(state, args).await,
        "list_prompt_facts" => handle_list_prompt_facts(state, args).await,
        "remove_prompt_fact" => handle_remove_prompt_fact(state, args).await,
        "kg_query" => handle_kg_query(state, args).await,
        // #4776: subject discovery — the read that makes `kg_query` usable
        // without already knowing a subject.
        "kg_list_subjects" => handle_kg_list_subjects(state, args).await,
        "memory_list" => handle_memory_list(state, args).await,
        "memory_forget" => handle_memory_forget(state, args).await,
        "palace_info" => handle_palace_info(state, args).await,
        "palace_compact" => handle_palace_compact(state, args).await,
        // #4906: report / repair drawers that have no vector.
        "palace_reembed" => handle_palace_reembed(state, args).await,
        // #5005: free drawers destroyed by a vector-id collision.
        "palace_unalias" => handle_palace_unalias(state, args).await,
        // #5000: verify a caller's OWN drawer ids, not the whole missing set.
        "palace_verify_embedded" => embed_audit::handle_palace_verify_embedded(state, args).await,
        // #5000 / #4786: every palace on disk, uncapped — the console report is
        // capped at 20 and shows an uncached palace as 0/0, i.e. healthy.
        "palace_embed_sweep" => embed_audit::handle_palace_embed_sweep(state, args).await,
        "kg_gaps" => handle_kg_gaps(state, args).await,
        "memory_recall_all" => handle_memory_recall_all(state, args).await,
        "get_prompt_context" => handle_get_prompt_context(state, args).await,
        "discover_aliases" => handle_discover_aliases(state, args).await,
        "kg_bootstrap" => handle_kg_bootstrap(state, args).await,
        "memory_send_message" => handle_memory_send_message(state, args).await,
        "upgrade" => handle_upgrade_tool(state, args).await,
        "console_metrics" => crate::console_metrics::handle_console_metrics(state, args).await,
        "chat_asset_capabilities" | "chat_asset_put" | "chat_asset_get" => {
            chat_assets::handle(state, name, args).await
        }
        "chat_session_create" => handle_chat_session_create(state, args).await,
        "chat_session_add_turn" => handle_chat_session_add_turn(state, args).await,
        "chat_session_get" => handle_chat_session_get(state, args).await,
        "chat_session_recall" => handle_chat_session_recall(state, args).await,
        "chat_session_list" => handle_chat_session_list(state, args).await,
        "chat_session_delete" => handle_chat_session_delete(state, args).await,
        "chat_turn_append" => handle_chat_turn_append(state, args).await,
        "dream_consolidate_room" => handle_dream_consolidate_room(state, args).await,
        "palace_dream" => handle_palace_dream(state, args).await,
        "task_add" => handle_task_add(state, args).await,
        "task_list" => handle_task_list(state, args).await,
        "task_complete" => handle_task_complete(state, args).await,
        // ADR-0027 T6 (#4805): the room surface — discovery, idempotent
        // creation, and the rename that repairs an `unresolved-*` label.
        "room_list" => handle_room_list(state, args).await,
        "room_create" => handle_room_create(state, args).await,
        "room_rename" => handle_room_rename(state, args).await,
        // ADR-0027 T9 (#4809): the wing surface — the scope axis over rooms.
        "wing_list" => handle_wing_list(state, args).await,
        "wing_create" => handle_wing_create(state, args).await,
        "wing_rename" => handle_wing_rename(state, args).await,
        other => anyhow::bail!("unknown tool: {other}"),
    }
}

#[cfg(all(test, feature = "server"))]
mod tests;
// #7493: the serialized-response byte ceiling, its truncation notice, and the
// descriptor/router consistency the enforcement table owns.
#[cfg(all(test, feature = "server"))]
mod byte_cap_tests;
// #10643: the near-duplicate window gate against Tier C slot rewrites.
#[cfg(all(test, feature = "server"))]
mod slot_gate_tests;
// #12271: `palace_reembed`'s forced mode and identity block.
#[cfg(all(test, feature = "server"))]
mod embedder_identity_tests;
