//! The three daemon calls `prompt-context` makes (#6286).
//!
//! Why: isolates the network hops — global hot facts, per-palace recall,
//! per-palace KG triples — so each can be read and extended without touching
//! the orchestration in `mod.rs`.
//!
//! What changed with ADR-0032: these were three `GET`s against
//! `/api/v1/kg/prompt-context`, `…/recall` and `…/kg/all`, built from a
//! `reqwest::Client` and a base URL read out of the `http_addr` discovery file.
//! They are now three [`crate::client::call_at`] frames against the daemon's
//! socket. Two of the three were already tool names the dispatcher routed —
//! `get_prompt_context` and `memory_recall` — so the REST routes were
//! duplicates; the third is the folded `memory.kg_all`.
//!
//! **No failure ever reaches the user as an error.** The global facts and the
//! triples degrade to empty. #14232: with exact lookup on, the recall degrades
//! to one line that says that the memory search did not answer. This runs inside
//! Claude Code's `UserPromptSubmit` hook, so a degraded or absent daemon must
//! cost the user nothing but the missing context. That is why each helper
//! keeps its error rather than propagating it, and why the caller passes a
//! sub-second budget.
//!
//! Test: `prompt_context_recalls_palace_drawers`,
//! `prompt_context_empty_palace_falls_back_to_global`.

use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};

use super::EMPTY_PLACEHOLDER;
use super::filter::{RawTriple, RecalledDrawer};
use super::search::{MemorySearch, recall_args};

/// How many triples to pull before filtering them in memory.
///
/// The filter is a substring scan over subjects, so 200 keeps it cheap while
/// covering any palace whose ambient facts are worth injecting at all.
const KG_TRIPLE_LIMIT: u64 = 200;

/// How the daemon's refusal names a palace that does not exist (#9751).
const PALACE_ABSENT: &str = "palace not found";

/// Fetch the global prompt-context block (workspace hot facts).
///
/// Why: keeps workspace-level aliases and conventions surfacing even when the
/// palace itself is empty.
/// What: calls `get_prompt_context`; returns `Some` only for a non-empty,
/// non-placeholder body. Any failure is `None`.
/// Test: `prompt_context_recalls_palace_drawers`,
/// `prompt_context_empty_palace_falls_back_to_global`.
pub(super) async fn fetch_global_prompt_context(
    socket: &Path,
    timeout: Duration,
) -> Option<String> {
    let result = crate::client::call_at(socket, "get_prompt_context", json!({}), timeout)
        .await
        .ok()?;
    // The tool answers a bare string when it has one; anything else is not a
    // block to inject.
    let body = match result {
        Value::String(s) => s,
        _ => return None,
    };
    let trimmed = body.trim();
    if trimmed.is_empty() || trimmed == EMPTY_PLACEHOLDER {
        None
    } else {
        Some(body)
    }
}

/// Fetch up to `top_k` recalled drawers from the palace.
///
/// Why (#134): surfacing relevant memories is the whole value of automatic
/// context injection.
/// What: calls `memory_recall`, which answers `{palace, query, results: [...],
/// context: [...]}` (the drawers are read by [`recalled_drawers`])
/// — the REST route this replaces returned the bare array, so the entries are
/// read out of `results` here. #14232: `literals` are the numbers and names of
/// the full prompt, which `prompt` may have lost. An unreachable daemon, a
/// refusal or an odd answer is [`MemorySearch::failed`], which the hook says in
/// one line when exact lookup is on. An empty prompt without a literal, and a project that has
/// no palace, are an empty search.
/// Test: `prompt_context_recalls_palace_drawers`,
/// `a_failed_search_is_said_only_with_the_switch_on`.
pub(super) async fn fetch_palace_recall(
    socket: &Path,
    timeout: Duration,
    palace: &str,
    prompt: &str,
    literals: &[String],
    top_k: usize,
    exact_on: bool,
) -> MemorySearch {
    let Some(args) = recall_args(palace, prompt, literals, top_k) else {
        return MemorySearch::default();
    };
    let result = match crate::client::call_at(socket, "memory_recall", args, timeout).await {
        Ok(result) => result,
        // A project without a palace has no memory to search.
        Err(e) if format!("{e:#}").contains(PALACE_ABSENT) => return MemorySearch::default(),
        Err(e) => {
            return MemorySearch::failed(exact_on, &format!("{e:#}"));
        }
    };
    let Some(entries) = result.get("results").and_then(Value::as_array) else {
        return MemorySearch::failed(exact_on, "no `results` in the answer");
    };
    // Only the literals were asked, and this daemon does not look them up: it
    // ranked by meaning alone, on a text that has none.
    if prompt.trim().is_empty() && result.get("text_search").is_none() {
        return MemorySearch::default();
    }
    let drawers = recalled_drawers(entries, result.get("context"), top_k);
    MemorySearch {
        drawers,
        unanswered: false,
        note: MemorySearch::note_of(&result),
    }
}

/// The drawers to inject: the matches and the essential rows, best first.
///
/// Why: mm-T0r — `memory_recall` now returns the L0/L1 rows in `context`,
/// apart from the matches. The hook injected the essential rows before, so it
/// keeps doing so: same rows, same score order, same `top_k` bound.
/// What: merges `results` with the `context` rows, sorts by `score`
/// descending (a row without one sorts last; ties keep their order), drops
/// the L0 identity row — it leaks the palace bootstrap message, which is noise
/// in the injection — and keeps the first `top_k`.
/// Test: `the_hook_still_injects_the_essential_rows_from_context`.
pub(super) fn recalled_drawers(
    results: &[Value],
    context: Option<&Value>,
    top_k: usize,
) -> Vec<RecalledDrawer> {
    let context = context
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let mut drawers: Vec<RecalledDrawer> = results
        .iter()
        .chain(context)
        .filter_map(RecalledDrawer::from_recall_entry)
        .filter(|d| d.layer.unwrap_or(0) > 0)
        .collect();
    let score = |d: &RecalledDrawer| d.score.unwrap_or(f32::NEG_INFINITY);
    drawers.sort_by(|a, b| score(b).total_cmp(&score(a)));
    drawers.truncate(top_k);
    drawers
}

/// Fetch active KG triples from the palace.
///
/// Why (#134): subject-anchored triples — `tga is_alias_for
/// trusty-git-analytics`, `rust is-a language` — are exactly the ambient facts
/// a model benefits from when the prompt names one of those subjects.
/// What: calls the folded `memory.kg_all` with a [`KG_TRIPLE_LIMIT`] page;
/// returns the raw triples, empty on any failure.
/// Test: `prompt_context_recalls_palace_drawers`.
pub(super) async fn fetch_palace_kg_triples(
    socket: &Path,
    timeout: Duration,
    palace: &str,
) -> Vec<RawTriple> {
    let Ok(result) = crate::client::call_at(
        socket,
        "memory.kg_all",
        json!({ "palace_id": palace, "limit": KG_TRIPLE_LIMIT }),
        timeout,
    )
    .await
    else {
        return Vec::new();
    };
    let Some(entries) = result.as_array() else {
        return Vec::new();
    };
    entries.iter().filter_map(RawTriple::from_value).collect()
}
