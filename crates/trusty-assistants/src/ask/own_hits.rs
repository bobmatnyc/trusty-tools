//! The own-palace filter on a memory read's recall hits (#13523).
//!
//! Why: with `TRUSTY_MEMORY_RULINGS_PALACES` set, trusty-memory folds rulings
//! from other palaces (e.g. `supervisor`) into an own-palace recall. #13536
//! makes each hit name its source palace as `palace_id`; this module is the
//! ask-side check on it, so a foreign drawer never reaches the assistant.
//! What: [`is_hit_list`] says which reads return recall hits; [`keep_own`]
//! keeps the hits whose `palace_id` is the own palace and drops every other,
//! failing closed on a result it cannot read. #13549: [`held_page`] applies the
//! same filter to the bound recalls (`tools::assistant_memory`).
//! Test: `super::tests::memory_read_tests` — the #13523 tests; `tests` — the
//! #13549 tests.

use serde_json::{Map, Value, json};
use trusty_code::mcp::composed_name;

use super::memory_read::MEMORY_SERVER;

/// The [`super::memory_read::MEMORY_READ_TOOLS`] whose result is not a list
/// of recall hits.
///
/// Why: `memory_list` (`drawers`), `kg_query` (`triples`) and
/// `kg_list_subjects` (`subjects`) read one palace and carry no `palace_id`,
/// so the filter would drop every row. Naming the exemptions, not the hit
/// lists, means a read added to the read list later (e.g.
/// `memory_recall_deep`) is filtered with no further change.
/// Test: `super::tests::memory_read_tests::only_reads_named_as_not_hit_lists_skip_the_filter`.
pub(crate) const NOT_HIT_LISTS: &[&str] = &["memory_list", "kg_query", "kg_list_subjects"];

/// The response key holding a recall's hits (`serialize_recall`, #13536).
const HITS: &str = "results";

/// Said on a page the filter shortened and the server had not folded.
const SHORTENED: &str = "Some hits were left out of this page; a narrower query may find others.";

/// Whether the composed tool `name` returns recall hits to filter.
/// Test: `super::tests::memory_read_tests::only_reads_named_as_not_hit_lists_skip_the_filter`.
pub(crate) fn is_hit_list(name: &str) -> bool {
    !NOT_HIT_LISTS
        .iter()
        .any(|tool| composed_name(MEMORY_SERVER, tool) == name)
}

/// What [`keep_own`] dropped.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Dropped {
    /// Hits naming another palace.
    pub foreign: usize,
    /// Hits whose `palace_id` is missing, `null` or not a string.
    pub unattributed: usize,
}

/// `text` (a recall result) with only the hits whose `palace_id` is `own`, or
/// the palace the daemon resolved `own` to ([`resolved_own`], #13550).
///
/// Why: #13523 — a folded ruling from another palace is not the assistant's
/// memory. The check fails closed: a hit with no string `palace_id` is
/// dropped, and a result that cannot be read is an error, never passed on.
/// What: `Err` (a reason with no result text) when `text` is not a JSON
/// object holding a `results` array. Otherwise the object re-serialized with
/// the own hits in order and every other field kept; when a hit was dropped,
/// `truncated` is `true`, `returned` is the kept count, and a page with no
/// `truncation_notice` gets one. Own hits are never dropped. `own` is
/// compared byte for byte with the `palace_id` the daemon stamps.
/// Limit: a daemon that sends no `resolved_palace` (before #13550) still drops
/// every own hit of an own palace configured as an alias (fail-closed).
/// Test: `super::tests::memory_read_tests::a_folded_ruling_from_another_palace_never_reaches_the_assistant`,
/// `super::tests::memory_read_tests::a_hit_without_a_string_palace_id_is_dropped_and_counted_without_its_content`,
/// `super::tests::memory_read_tests::a_recall_whose_every_hit_is_foreign_is_an_empty_page_not_an_error`,
/// `super::tests::memory_read_tests::a_recall_result_with_no_hits_array_fails_and_never_passes_through`,
/// `tests::an_aliased_own_palace_keeps_its_own_hits_and_drops_a_foreign_one`.
pub(crate) fn keep_own(own: &str, text: &str) -> Result<(String, Dropped), &'static str> {
    let mut page: Value =
        serde_json::from_str(text).map_err(|_| "refused: the recall result is not JSON")?;
    let dropped = filter_page(own, &mut page)?;
    Ok((page.to_string(), dropped))
}

/// `page`, the result of the bound memory tool `tool`, with only the hits of
/// `held`; unchanged when `held` is `None`.
///
/// Why: #13549 — the bound recalls returned every hit the daemon sent.
/// What: [`keep_own`]'s filter on a parsed page, with `held`, the palace the
/// call requested, as the own one (`assistant_memory::args::held_palace`). The
/// dropped counts, never hit content, are logged at warn; a page it cannot
/// read is an error that carries none of its text.
/// Test: `tests::a_bound_deep_recall_returns_only_own_palace_hits`,
/// `tests::a_bound_deep_recall_without_a_hits_array_is_an_error`,
/// `crate::tools::assistant_memory::args::cross_palace_tests::plain_recall_with_the_setting_off_returns_own_hits_only`.
pub(crate) fn held_page(tool: &str, held: Option<&str>, mut page: Value) -> anyhow::Result<Value> {
    let Some(held) = held else {
        return Ok(page);
    };
    let dropped = filter_page(held, &mut page).map_err(anyhow::Error::msg)?;
    if dropped != Dropped::default() {
        tracing::warn!(
            tool = %tool,
            foreign = dropped.foreign,
            unattributed = dropped.unattributed,
            "#13549: bound memory recall dropped hits not from the requested palace"
        );
    }
    Ok(page)
}

/// The canonical id the daemon resolved `own` to, from the envelope of `page`.
///
/// Why: #13550 — hits carry the canonical id, so an own palace configured as
/// an alias never matched its own hits. This widens what the filter accepts,
/// so it is read only from the envelope of a request that named `own`.
/// What: the top-level `resolved_palace` when it is a non-empty string and the
/// envelope's `palace` (the requested name, echoed) is `own`; else `None`,
/// which leaves the strict own-name rule. Hit fields are never consulted.
/// Test: `tests::a_missing_or_malformed_resolved_palace_keeps_the_strict_own_name_rule`,
/// `tests::a_resolved_palace_not_from_an_own_palace_request_widens_nothing`.
fn resolved_own(own: &str, page: &Map<String, Value>) -> Option<String> {
    if page.get("palace").and_then(Value::as_str) != Some(own) {
        return None;
    }
    page.get("resolved_palace")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
}

/// Drop every hit of `page` that is not from `own`; see [`keep_own`].
fn filter_page(own: &str, page: &mut Value) -> Result<Dropped, &'static str> {
    let map = page
        .as_object_mut()
        .ok_or("refused: the recall result is not a JSON object")?;
    // #13550: an aliased own palace's hits carry the canonical id.
    let resolved = resolved_own(own, map);
    let is_own = |palace: &str| palace == own || resolved.as_deref() == Some(palace);
    let hits = match map.get_mut(HITS) {
        Some(Value::Array(hits)) => std::mem::take(hits),
        _ => return Err("refused: the recall result has no hits array"),
    };
    let mut dropped = Dropped::default();
    let kept: Vec<Value> = hits
        .into_iter()
        .filter(|hit| match hit.get("palace_id") {
            Some(Value::String(palace)) if is_own(palace) => true,
            Some(Value::String(_)) => {
                dropped.foreign += 1;
                false
            }
            // #13523: fail closed on a hit that names no palace.
            _ => {
                dropped.unattributed += 1;
                false
            }
        })
        .collect();
    let returned = kept.len();
    map.insert(HITS.into(), Value::Array(kept));
    if dropped != Dropped::default() {
        // #13523: a shortened page is never reported as complete.
        map.insert("truncated".into(), json!(true));
        map.insert("returned".into(), json!(returned));
        map.entry("truncation_notice").or_insert(json!(SHORTENED));
    }
    debug_assert!(map.get(HITS).and_then(Value::as_array).is_some_and(|h| {
        h.iter()
            .all(|h| h["palace_id"].as_str().is_some_and(is_own))
    }));
    Ok(dropped)
}

// #13549: kept out of `ask/tests/` so it adds no line to that module's list.
#[cfg(test)]
#[path = "own_hits_tests.rs"]
mod tests;
