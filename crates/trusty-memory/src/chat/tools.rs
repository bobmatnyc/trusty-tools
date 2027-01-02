//! Chat tool definitions + the `execute_*` dispatcher set.
//!
//! Why: the chat assistant's tool surface (`all_tools`) and the in-process
//! dispatcher that runs each tool (`execute_tool` + the per-tool `execute_*`
//! functions) form one cohesive concern split out of the former monolithic
//! `chat.rs` (issue #607).
//! What: `ChatBody`, `MAX_TOOL_ROUNDS`, `all_tools`, `execute_tool`, and every
//! `execute_*` helper, moved verbatim. Visibility unchanged.
//! Test: `all_tools_returns_expected_set`,
//! `execute_tool_dispatches_known_tools` in `tools_tests.rs`.

use crate::AppState;
use crate::engine::PalaceRegistry;
use crate::engine::dream::PersistedDreamStats;
use crate::engine::palace::{PalaceId, RoomType};
use crate::engine::retrieval::RecallResult;
use crate::engine::store::kg::Triple;
use crate::kg_write::CachePolicy;
use crate::service::core_recall::{RankedHit, RankedRecall};
use crate::service::helpers::{collect_palace_stats, list_palaces_blocking};
use crate::service::recall_stream::RecallAllScope;
use crate::service::{
    DreamStatusPayload, MemoryService, ServiceError, load_user_config, palace_info_from,
};
use serde::Deserialize;
use serde_json::{Value, json};
use trusty_common::{ChatMessage, ToolDef};

// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct ChatBody {
    #[serde(default)]
    pub palace_id: Option<String>,
    pub message: String,
    #[serde(default)]
    pub history: Vec<ChatMessage>,
    /// Optional existing chat-session id; when provided we load+append+save.
    #[serde(default)]
    pub session_id: Option<String>,
}

/// Hard cap on the number of `tool -> assistant` round trips per chat turn.
///
/// Why: Without a bound, a malicious or confused model could request tools
/// indefinitely; 10 is generous enough for any realistic plan-and-act loop
/// while still terminating quickly when the model gets stuck.
pub(crate) const MAX_TOOL_ROUNDS: usize = 10;

/// Build the complete set of tool definitions the chat assistant can call.
///
/// Why: Centralizing the tool surface keeps the wire schema, the dispatcher in
/// `execute_tool`, and the system prompt in lock-step — adding a new tool means
/// editing this one function plus a match arm.
/// What: Returns the 11 read/write tools spanning palace introspection,
/// memory recall/create, KG read/write, and daemon status.
/// Test: `all_tools_returns_expected_set` asserts names and required-arg shape.
pub(crate) fn all_tools() -> Vec<ToolDef> {
    vec![
        ToolDef {
            name: "list_palaces".into(),
            description: "List all memory palaces on this machine with their metadata (id, name, description, counts).".into(),
            parameters: json!({ "type": "object", "properties": {}, "required": [] }),
        },
        ToolDef {
            name: "get_palace".into(),
            description: "Get details for a specific palace by id.".into(),
            parameters: json!({
                "type": "object",
                "properties": { "palace_id": { "type": "string", "description": "Palace id (kebab-case)" } },
                "required": ["palace_id"],
            }),
        },
        ToolDef {
            name: "recall_memories".into(),
            description: "Semantic search for memories in a palace. Returns {results, text_search?}: the top-k most relevant drawers ranked by similarity to the query. A drawer that holds a number or name of the query exactly is returned with exact_match; text_search.note says how many were found, or that some memories could not be checked. With no text_search in the result, no text search was made.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "palace_id": { "type": "string" },
                    "query": { "type": "string", "description": "Free-text query" },
                    "top_k": { "type": "integer", "minimum": 1, "maximum": 50, "default": 5 }
                },
                "required": ["palace_id", "query"],
            }),
        },
        ToolDef {
            name: "list_drawers".into(),
            description: "List all drawers (memories) in a palace, most recent first.".into(),
            parameters: json!({
                "type": "object",
                "properties": { "palace_id": { "type": "string" } },
                "required": ["palace_id"],
            }),
        },
        ToolDef {
            name: "kg_query".into(),
            description: "Query the temporal knowledge graph for all currently-active triples whose subject matches.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "palace_id": { "type": "string" },
                    "subject": { "type": "string" }
                },
                "required": ["palace_id", "subject"],
            }),
        },
        ToolDef {
            name: "get_config".into(),
            description: "Get the trusty-memory daemon's configuration (provider, model, data root). API keys are masked.".into(),
            parameters: json!({ "type": "object", "properties": {}, "required": [] }),
        },
        ToolDef {
            name: "get_status".into(),
            description: "Get daemon health: version, palace count, totals for drawers/vectors/triples.".into(),
            parameters: json!({ "type": "object", "properties": {}, "required": [] }),
        },
        ToolDef {
            name: "get_dream_status".into(),
            description: "Get aggregated dreamer activity across all palaces (merged/pruned/compacted counts, last run timestamp).".into(),
            parameters: json!({ "type": "object", "properties": {}, "required": [] }),
        },
        ToolDef {
            name: "get_palace_dream_status".into(),
            description: "Get dreamer activity stats for a specific palace.".into(),
            parameters: json!({
                "type": "object",
                "properties": { "palace_id": { "type": "string" } },
                "required": ["palace_id"],
            }),
        },
        ToolDef {
            name: "create_memory".into(),
            description: "Store a new memory (drawer) in a palace. The content is embedded and inserted into the vector index plus the drawer table.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "palace_id": { "type": "string" },
                    "content": { "type": "string", "description": "Verbatim memory text" },
                    "room": { "type": "string", "description": "Room name (Frontend/Backend/Testing/Planning/Documentation/Research/Configuration/Meetings/General or a custom name); defaults to General." },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "importance": { "type": "number", "minimum": 0.0, "maximum": 1.0, "default": 0.5 }
                },
                "required": ["palace_id", "content"],
            }),
        },
        ToolDef {
            name: "kg_assert".into(),
            description: "Assert a knowledge-graph triple. Any prior active triple with the same (subject, predicate) is closed out (valid_to set to now) before the new one is inserted.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "palace_id": { "type": "string" },
                    "subject": { "type": "string" },
                    "predicate": { "type": "string" },
                    "object": { "type": "string" },
                    "confidence": { "type": "number", "minimum": 0.0, "maximum": 1.0, "default": 1.0 }
                },
                "required": ["palace_id", "subject", "predicate", "object"],
            }),
        },
        ToolDef {
            name: "memory_recall_all".into(),
            // #9299: the default scope and `coverage` are part of the contract.
            description: "Semantic search across palaces: by default (`scope: \"resident\"`) only the palaces already loaded in memory, opening none; with `scope: \"all\"`, every non-empty palace on disk, opened as needed, which is slower. Every response reports `coverage`: `\"complete\"` when every palace on disk was searched or skipped as empty, `\"partial\"` otherwise, with `palaces_total`, `palaces_searched`, `palaces_skipped`, `palaces_not_searched`, `not_searched_by_reason`, `open_failed` and `search_failed`, plus `deadline_exceeded` and `palaces_not_reached` (#11255: a `scope: \"all\"` walk stops at its deadline and returns what it gathered). Each result includes a `palace_id` field identifying its source.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "q": { "type": "string", "description": "Free-text query" },
                    "top_k": { "type": "integer", "minimum": 1, "maximum": 50, "default": 10 },
                    "deep": { "type": "boolean", "default": false },
                    "scope": { "type": "string", "enum": ["resident", "all"], "default": "resident", "description": "resident: search loaded palaces only, open none. all: open and search every non-empty palace (ADR-0071)." }
                },
                "required": ["q"],
            }),
        },
    ]
}

/// Execute a tool call against the live `AppState`.
///
/// Why: We want the model's tool invocations to call the same Rust paths the
/// HTTP handlers use — no extra HTTP round-trip, no JSON re-parsing, and the
/// results always reflect this daemon's view of the world.
/// What: Parses `arguments` as JSON, dispatches by tool name, returns a JSON
/// value that becomes the `role: "tool"` message content. Errors are caught
/// and returned as `{"error": "..."}` JSON so the model can react.
/// Test: `execute_tool_dispatches_known_tools` covers the dispatch path and
/// the unknown-tool error case.
pub(crate) async fn execute_tool(name: &str, args: &str, state: &AppState) -> Value {
    let parsed: Value = serde_json::from_str(args).unwrap_or(json!({}));
    match name {
        "list_palaces" => execute_list_palaces(state).await,
        "get_palace" => match parsed.get("palace_id").and_then(|v| v.as_str()) {
            Some(id) => execute_get_palace(state, id).await,
            None => json!({ "error": "missing required argument: palace_id" }),
        },
        "recall_memories" => {
            let pid = parsed.get("palace_id").and_then(|v| v.as_str());
            let q = parsed.get("query").and_then(|v| v.as_str());
            let top_k = parsed.get("top_k").and_then(|v| v.as_u64()).unwrap_or(5) as usize;
            match (pid, q) {
                (Some(p), Some(q)) => execute_recall(state, p, q, top_k).await,
                _ => json!({ "error": "missing required argument(s): palace_id, query" }),
            }
        }
        "list_drawers" => match parsed.get("palace_id").and_then(|v| v.as_str()) {
            Some(id) => execute_list_drawers(state, id).await,
            None => json!({ "error": "missing required argument: palace_id" }),
        },
        "kg_query" => {
            let pid = parsed.get("palace_id").and_then(|v| v.as_str());
            let subj = parsed.get("subject").and_then(|v| v.as_str());
            match (pid, subj) {
                (Some(p), Some(s)) => execute_kg_query(state, p, s).await,
                _ => json!({ "error": "missing required argument(s): palace_id, subject" }),
            }
        }
        "get_config" => execute_get_config(state),
        "get_status" => execute_get_status(state).await,
        "get_dream_status" => execute_get_dream_status(state).await,
        "get_palace_dream_status" => match parsed.get("palace_id").and_then(|v| v.as_str()) {
            Some(id) => execute_get_palace_dream_status(state, id).await,
            None => json!({ "error": "missing required argument: palace_id" }),
        },
        "create_memory" => {
            let pid = parsed.get("palace_id").and_then(|v| v.as_str());
            let content = parsed.get("content").and_then(|v| v.as_str());
            let room = parsed.get("room").and_then(|v| v.as_str());
            let tags: Vec<String> = parsed
                .get("tags")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|t| t.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            let importance = parsed
                .get("importance")
                .and_then(|v| v.as_f64())
                .map(|f| f as f32)
                .unwrap_or(0.5);
            match (pid, content) {
                (Some(p), Some(c)) => {
                    execute_create_memory(state, p, c, room, tags, importance).await
                }
                _ => json!({ "error": "missing required argument(s): palace_id, content" }),
            }
        }
        "kg_assert" => {
            let pid = parsed.get("palace_id").and_then(|v| v.as_str());
            let subj = parsed.get("subject").and_then(|v| v.as_str());
            let pred = parsed.get("predicate").and_then(|v| v.as_str());
            let obj = parsed.get("object").and_then(|v| v.as_str());
            let conf = parsed
                .get("confidence")
                .and_then(|v| v.as_f64())
                .map(|f| f as f32)
                .unwrap_or(1.0);
            match (pid, subj, pred, obj) {
                (Some(p), Some(s), Some(pr), Some(o)) => {
                    execute_kg_assert(state, p, s, pr, o, conf).await
                }
                _ => json!({
                    "error": "missing required argument(s): palace_id, subject, predicate, object"
                }),
            }
        }
        "memory_recall_all" => {
            let q = parsed.get("q").and_then(|v| v.as_str());
            let top_k = parsed.get("top_k").and_then(|v| v.as_u64()).unwrap_or(10) as usize;
            let deep = parsed
                .get("deep")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            // #9299: an unknown scope is an error, never a silent default.
            match (q, RecallAllScope::parse(parsed.get("scope"))) {
                (Some(q), Ok(scope)) => execute_recall_all(state, q, top_k, deep, scope).await,
                (None, _) => json!({ "error": "missing required argument: q" }),
                (_, Err(e)) => json!({ "error": format!("{e:#}") }),
            }
        }
        _ => json!({ "error": format!("unknown tool: {name}") }),
    }
}

/// Chat-surface twin of `MemoryService::list_palaces` (issue #4637).
///
/// Why: shares the fix, not just the shape — this path had the identical
/// force-open-every-palace loop, so it was identically unusable at 5,794
/// palaces. Rows for uncached palaces carry `cached: false` and zero counts.
/// What: lists palaces on the blocking pool, enriches each row from the
/// registry's open-handle cache via `peek`.
/// Test: `list_palaces_does_not_open_uncached_palaces` covers the shared
/// `palace_info_from` contract this relies on.
async fn execute_list_palaces(state: &AppState) -> Value {
    let palaces = match list_palaces_blocking(state).await {
        Ok(v) => v,
        Err(e) => return json!({ "error": format!("{e:#}") }),
    };
    let out: Vec<Value> = palaces
        .into_iter()
        .map(|p| {
            // #4637: peek() not open_palace() — full-registry open is O(n) cold disk I/O
            let handle = state.registry.peek(&p.id);
            let info = palace_info_from(&p, handle.as_ref());
            serde_json::to_value(info).unwrap_or(json!({}))
        })
        .collect();
    json!(out)
}

async fn execute_get_palace(state: &AppState, id: &str) -> Value {
    let palaces = match PalaceRegistry::list_palaces(&state.data_root) {
        Ok(v) => v,
        Err(e) => return json!({ "error": format!("list palaces: {e:#}") }),
    };
    match palaces.into_iter().find(|p| p.id.0 == id) {
        Some(p) => {
            let handle = state.registry.open_palace(&state.data_root, &p.id).ok();
            serde_json::to_value(palace_info_from(&p, handle.as_ref())).unwrap_or(json!({}))
        }
        None => json!({ "error": format!("palace not found: {id}") }),
    }
}

/// Chat `recall_memories`: the ranked per-palace recall (#8246).
///
/// Why: this tool called the retrieval layer directly and so skipped the
/// stale-snapshot demotion every MCP recall applies.
/// What: `{results, text_search?}` from the service's checked recall. A row
/// that holds a number or name of the question carries `exact_match`, and
/// `text_search.note` says what the text search found (#14232). Before #14232
/// this was a bare array, which had no place for that.
/// A palace still opening answers `{error, kind: "palace_opening", retryable:
/// true, palace, waited_ms}` (#11255).
/// Test: `demotion_applies_on_every_recall_surface` covers the shared method;
/// `chat_recall_memories_answers_palace_opening_for_a_stalled_open`,
/// `the_chat_tool_returns_the_report_beside_the_rows`.
async fn execute_recall(state: &AppState, palace_id: &str, query: &str, top_k: usize) -> Value {
    // #8246: route through the service so the chat tool demotes too.
    let ranked = MemoryService::new(state.clone())
        .recall_ranked_checked(palace_id, query, top_k, false)
        .await;
    match ranked {
        Ok(ranked) => recall_answer(&ranked),
        // #11255: a palace still opening is retryable; the caller can branch on
        // `kind` / `retryable` instead of reading it as "no memories".
        Err(ServiceError::PalaceOpening(opening)) => {
            let mut out = opening.rpc_data();
            out["error"] = json!(format!("recall {palace_id}: {opening}"));
            out
        }
        Err(e) => json!({ "error": format!("recall {palace_id}: {e}") }),
    }
}

/// The `recall_memories` answer for a finished recall.
/// Test: `every_failure_reaches_the_chat_tool_and_the_context`.
pub(super) fn recall_answer(ranked: &RankedRecall) -> Value {
    let rows: Vec<Value> = ranked.hits.iter().map(recall_row).collect();
    let mut out = json!({ "results": rows });
    // #14699: the L0/L1 rows, apart from the matches; absent when none.
    if !ranked.context.is_empty() {
        let context: Vec<Value> = ranked.context.iter().map(context_row).collect();
        out["context"] = json!(context);
    }
    if let Some(report) = &ranked.text_search {
        out["text_search"] = json!(report);
    }
    if ranked.supersession_unverified {
        out["supersession_unverified"] = json!(true);
    }
    out
}

fn recall_row(hit: &RankedHit) -> Value {
    let mut row = context_row(&hit.result);
    if !hit.exact_match.is_empty() {
        row["exact_match"] = json!(hit.exact_match);
    }
    row
}

/// One recall row without the exact-match marks.
fn context_row(r: &RecallResult) -> Value {
    json!({
        "drawer_id": r.drawer.id.to_string(),
        "content": r.drawer.content(),
        "importance": r.drawer.importance,
        "tags": r.drawer.tags,
        "score": r.score,
        "layer": r.layer,
    })
}

/// Chat `memory_recall_all`: the ranked cross-palace recall (#8246).
///
/// Why: this was a copy of `MemoryService::recall_all` without its demotion.
/// What: delegates to [`MemoryService::recall_all_scoped`]; the same
/// `results` object with the ADR-0071 coverage fields (#9299).
/// Test: `demotion_applies_on_every_recall_surface` covers the shared method;
/// `open_failure_is_reported_on_every_surface` drives this entry point.
pub(crate) async fn execute_recall_all(
    state: &AppState,
    query: &str,
    top_k: usize,
    deep: bool,
    scope: RecallAllScope,
) -> Value {
    // #8246: one implementation, so the chat surface demotes as well.
    MemoryService::new(state.clone())
        .recall_all_scoped(query, top_k, deep, scope)
        .await
}

async fn execute_list_drawers(state: &AppState, palace_id: &str) -> Value {
    let handle = match state
        .registry
        .open_palace(&state.data_root, &PalaceId::new(palace_id))
    {
        Ok(h) => h,
        Err(e) => return json!({ "error": format!("open palace {palace_id}: {e:#}") }),
    };
    let drawers = handle.list_drawers(None, None, 200);
    serde_json::to_value(drawers).unwrap_or(json!([]))
}

async fn execute_kg_query(state: &AppState, palace_id: &str, subject: &str) -> Value {
    let handle = match state
        .registry
        .open_palace(&state.data_root, &PalaceId::new(palace_id))
    {
        Ok(h) => h,
        Err(e) => return json!({ "error": format!("open palace {palace_id}: {e:#}") }),
    };
    match handle.kg.query_active(subject).await {
        Ok(triples) => serde_json::to_value(triples).unwrap_or(json!([])),
        Err(e) => json!({ "error": format!("kg query: {e:#}") }),
    }
}

fn execute_get_config(state: &AppState) -> Value {
    let cfg = load_user_config().unwrap_or_default();
    json!({
        "openrouter_configured": !cfg.openrouter_api_key.is_empty(),
        "openrouter_model": cfg.openrouter_model,
        "local_model": {
            "enabled": cfg.local_model.enabled,
            "base_url": cfg.local_model.base_url,
            "model": cfg.local_model.model,
        },
        "data_root": state.data_root.display().to_string(),
    })
}

/// Chat-surface twin of `MemoryService::status` (issue #4637).
///
/// Why: this had a byte-identical inline copy of the `collect_palace_stats`
/// loop — including the force-open-every-palace bug. It now delegates to the
/// shared helper so the fix (and any future one) lands once, and it reports
/// `cached_palace_count` so the changed meaning of the totals is on the wire
/// here too.
/// What: lists palaces on the blocking pool, sums counts across the
/// cache-resident subset via `collect_palace_stats`.
/// Test: `status_does_not_open_uncached_palaces` covers the shared helper.
async fn execute_get_status(state: &AppState) -> Value {
    let palaces = list_palaces_blocking(state).await.unwrap_or_default();
    // #4637: peek() not open_palace() — full-registry open is O(n) cold disk I/O
    let stats = collect_palace_stats(state, palaces.iter().map(|p| &p.id));
    json!({
        "version": state.version,
        "palace_count": palaces.len(),
        "default_palace": state.default_palace,
        "data_root": state.data_root.display().to_string(),
        "total_drawers": stats.total_drawers,
        "total_vectors": stats.total_vectors,
        "total_kg_triples": stats.total_kg_triples,
        "cached_palace_count": stats.cached_palace_count,
    })
}

pub(crate) async fn execute_get_dream_status(state: &AppState) -> Value {
    let palaces = PalaceRegistry::list_palaces(&state.data_root).unwrap_or_default();
    let mut out = DreamStatusPayload::default();
    let mut latest: Option<chrono::DateTime<chrono::Utc>> = None;
    for p in palaces {
        let data_dir = state.data_root.join(p.id.as_str());
        let snap = match PersistedDreamStats::load(&data_dir) {
            Ok(Some(s)) => s,
            _ => continue,
        };
        out.merged = out.merged.saturating_add(snap.stats.merged);
        out.pruned = out.pruned.saturating_add(snap.stats.pruned);
        out.compacted = out.compacted.saturating_add(snap.stats.compacted);
        out.closets_updated = out
            .closets_updated
            .saturating_add(snap.stats.closets_updated);
        out.duration_ms = out.duration_ms.saturating_add(snap.stats.duration_ms);
        latest = match latest {
            Some(t) if t >= snap.last_run_at => Some(t),
            _ => Some(snap.last_run_at),
        };
    }
    out.last_run_at = latest;
    serde_json::to_value(out).unwrap_or(json!({}))
}

async fn execute_get_palace_dream_status(state: &AppState, palace_id: &str) -> Value {
    let data_dir = state.data_root.join(palace_id);
    if !data_dir.exists() {
        return json!({ "error": format!("palace not found: {palace_id}") });
    }
    match PersistedDreamStats::load(&data_dir) {
        Ok(Some(s)) => serde_json::to_value(DreamStatusPayload::from(s)).unwrap_or(json!({})),
        Ok(None) => serde_json::to_value(DreamStatusPayload::default()).unwrap_or(json!({})),
        Err(e) => json!({ "error": format!("read dream stats: {e:#}") }),
    }
}

async fn execute_create_memory(
    state: &AppState,
    palace_id: &str,
    content: &str,
    room: Option<&str>,
    tags: Vec<String>,
    importance: f32,
) -> Value {
    let handle = match state
        .registry
        .open_palace(&state.data_root, &PalaceId::new(palace_id))
    {
        Ok(h) => h,
        Err(e) => return json!({ "error": format!("open palace {palace_id}: {e:#}") }),
    };
    let room = room.map(RoomType::parse).unwrap_or(RoomType::General);
    match handle
        .remember(content.to_string(), room, tags, importance)
        .await
    {
        Ok(id) => json!({ "drawer_id": id.to_string(), "status": "stored" }),
        Err(e) => json!({ "error": format!("remember: {e:#}") }),
    }
}

/// Assert a KG triple on behalf of the chat assistant.
///
/// #4888: `predicate` and `object` come straight from the model's tool call,
/// so this can write any of the four hot predicates at any length. Without the
/// admission gate an ordinary chat turn could push the always-injected surface
/// past 20 facts, or land an unbounded one — defeating both limits through the
/// path users hit most routinely. The refusal is returned as `{"error": …}`
/// like every other failure here, so the model sees it and can retire a fact.
///
/// #4905: it also owed the prompt-cache rebuild and never ran it, so a user who
/// told the assistant to remember a standing rule got a success report and a
/// rule that reached no later turn. Routing through
/// [`crate::kg_write::assert_triple`] makes that structural rather than
/// remembered.
/// Test: `chat_kg_assert_refreshes_prompt_cache`,
/// `chat_kg_assert_reports_tier_s_refusal_without_writing` in
/// `web::tests::chat_tests`.
async fn execute_kg_assert(
    state: &AppState,
    palace_id: &str,
    subject: &str,
    predicate: &str,
    object: &str,
    confidence: f32,
) -> Value {
    let handle = match state
        .registry
        .open_palace(&state.data_root, &PalaceId::new(palace_id))
    {
        Ok(h) => h,
        Err(e) => return json!({ "error": format!("open palace {palace_id}: {e:#}") }),
    };
    let triple = Triple {
        subject: subject.to_string(),
        predicate: predicate.to_string(),
        object: object.to_string(),
        valid_from: chrono::Utc::now(),
        valid_to: None,
        confidence,
        provenance: Some("chat:assistant".to_string()),
    };
    // #4905: the shared entry point owns admission, the write, and the
    // prompt-cache refresh, so a fact written from chat reaches later turns.
    match crate::kg_write::assert_triple(state, &handle, triple, CachePolicy::Inline).await {
        Ok(_) => json!({ "status": "asserted" }),
        Err(e) => json!({ "error": format!("{e:#}") }),
    }
}
