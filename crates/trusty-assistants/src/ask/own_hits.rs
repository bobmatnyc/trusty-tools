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
use crate::assistants::memory_policy::same_palace;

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

/// The error for a recall whose hits cannot be told to be the own palace's
/// (#13891). It reaches the model on the bound tools; the ask shows its own
/// read-failed lead and logs this. It says nothing of the dropped hits.
const UNCHECKED: &str =
    "memory could not be checked, so it is not known whether anything is saved about this";

/// How trusty-memory's note starts to speak of another store (#14232).
const RULING_ELSEWHERE: &str = "A ruling in another store holds ";

/// The one sentence that can follow it.
const NOT_LOOKED_UP: &str = " Not looked up: ";

/// The reason code of a store that was not searched (#14232).
const STORE_NOT_SEARCHED: &str = "palace_not_searched";

/// Words of a note that is not about the own store alone.
const FOREIGN_WORDS: &[&str] = &["another store", "store searched", "stores searched"];

/// Said in place of a note that speaks of another store in unknown words.
const REPORT_UNREADABLE: &str =
    "What the search for exact matches checked in this store could not be read.";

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

/// The palace a recall is held to.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Held<'a> {
    /// The palace name the request carries.
    pub palace: &'a str,
    /// The id the sharing check approved for `palace`
    /// (`memory_policy::ensure_unshared`, #13550), the only one the daemon may
    /// have resolved it to. `None` only for an explicit cross-palace read,
    /// which the check does not cover: any resolved id is accepted.
    pub reaches: Option<&'a str>,
}

/// `text` (a recall result) with only the hits whose `palace_id` is the
/// `held` name, or the approved palace the daemon resolved it to
/// ([`Resolution`], #13550).
///
/// Why: #13523 — a folded ruling from another palace is not the assistant's
/// memory. The check fails closed: a hit with no string `palace_id` is
/// dropped, and a result that cannot be read is an error, never passed on.
/// What: `Err` (a reason with no result text) when `text` is not a JSON
/// object holding a `results` array, or when [`filter_page`] finds that the
/// own palace was not checked (#13891). Otherwise the object re-serialized with
/// the own hits in order and every other field kept; when a hit was dropped,
/// `truncated` is `true`, `returned` is the kept count, and a page with no
/// `truncation_notice` gets one. A `palace_id` is compared byte for byte with
/// the held name and the resolved id.
/// Limit: a daemon that sends no `resolved_palace` (before #13550) still drops
/// every own hit of an own palace configured as an alias (fail-closed).
/// Test: `super::tests::memory_read_tests::a_folded_ruling_from_another_palace_never_reaches_the_assistant`,
/// `super::tests::memory_read_tests::a_hit_without_a_string_palace_id_is_dropped_and_counted_without_its_content`,
/// `super::tests::memory_read_tests::a_recall_whose_every_hit_is_foreign_is_an_empty_page_not_an_error`,
/// `super::tests::memory_read_tests::a_recall_result_with_no_hits_array_fails_and_never_passes_through`,
/// `tests::a_shortened_page_keeps_its_text_and_discloses_no_dropped_hit`,
/// `tests::an_aliased_own_palace_keeps_its_own_hits_and_drops_a_foreign_one`.
pub(crate) fn keep_own(held: Held<'_>, text: &str) -> Result<(String, Dropped), &'static str> {
    let mut page: Value =
        serde_json::from_str(text).map_err(|_| "refused: the recall result is not JSON")?;
    let dropped = filter_page(held, &mut page)?;
    Ok((page.to_string(), dropped))
}

/// `page`, the result of the bound memory tool `tool`, with only the hits of
/// `held`; unchanged when `held` is `None`.
///
/// Why: #13549 — the bound recalls returned every hit the daemon sent.
/// What: [`keep_own`]'s filter on a parsed page, held to the palace the
/// call requested (`assistant_memory::args::held_palace`). The
/// dropped counts, never hit content, are logged at warn; a page it cannot
/// read is an error that carries none of its text.
/// Test: `tests::a_bound_deep_recall_returns_only_own_palace_hits`,
/// `tests::a_bound_deep_recall_without_a_hits_array_is_an_error`,
/// `crate::tools::assistant_memory::args::cross_palace_tests::plain_recall_with_the_setting_off_returns_own_hits_only`.
pub(crate) fn held_page(
    tool: &str,
    held: Option<Held<'_>>,
    mut page: Value,
) -> anyhow::Result<Value> {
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

/// Which palace the envelope of a page says the daemon searched (#13550).
#[derive(Debug, PartialEq, Eq)]
enum Resolution {
    /// Not said, or said for another request: only the held name is accepted.
    Unnamed,
    /// The palace the held name may reach, as the daemon spells its id.
    Accepted(String),
    /// Another palace than the approved one: no hit is accepted.
    Refused,
}

/// The [`Resolution`] of `page` for `held`.
///
/// Why: #13550 — hits carry the canonical id, so an own palace configured as
/// an alias never matched its own hits. The daemon's word alone is not enough:
/// the alias may have moved since the sharing check, or the daemon may use
/// another data directory, and the id is then another assistant's palace.
/// What: reads the top-level `resolved_palace` when it is a non-empty string
/// and the envelope's `palace` (the requested name, echoed) is the held one.
/// It is accepted when it is the approved id ([`same_palace`], as the check
/// compares), or when `held` names none. Hit fields are never consulted.
/// Test: `tests::a_missing_or_malformed_resolved_palace_keeps_the_strict_own_name_rule`,
/// `tests::a_resolved_palace_not_from_an_own_palace_request_widens_nothing`,
/// `tests::a_resolved_palace_the_check_did_not_approve_keeps_no_hit`.
fn resolution(held: Held<'_>, page: &Map<String, Value>) -> Resolution {
    if page.get("palace").and_then(Value::as_str) != Some(held.palace) {
        return Resolution::Unnamed;
    }
    match page.get("resolved_palace").and_then(Value::as_str) {
        None | Some("") => Resolution::Unnamed,
        Some(id)
            if held
                .reaches
                .is_none_or(|approved| same_palace(approved, id)) =>
        {
            Resolution::Accepted(id.to_string())
        }
        Some(_) => Resolution::Refused,
    }
}

/// Drop every hit of `page` that is not from `held`; see [`keep_own`].
///
/// Why: #13891 — an empty page reads as "nothing is saved", and a narrower
/// query cannot help when the service names no palace or searched another one.
/// What: [`UNCHECKED`] when the daemon resolved another palace than the
/// approved one, with or without hits, or when no hit was kept and at least one
/// named no palace, so it may have been an own one. The counts go to the log
/// only. When every dropped hit names another palace the page stays a page.
/// Test: `tests::a_recall_whose_every_hit_names_no_palace_says_memory_could_not_be_checked`,
/// `tests::a_recall_of_only_foreign_and_unnamed_hits_says_memory_could_not_be_checked`,
/// `tests::a_resolved_palace_the_check_did_not_approve_keeps_no_hit`,
/// `tests::a_recall_that_finds_nothing_is_unchanged`,
/// `crate::assistants::memory_policy::alias_tests::a_recall_whose_hits_name_no_palace_is_unchecked_for_every_caller`.
fn filter_page(held: Held<'_>, page: &mut Value) -> Result<Dropped, &'static str> {
    let map = page
        .as_object_mut()
        .ok_or("refused: the recall result is not a JSON object")?;
    // #13550: an aliased own palace's hits carry the canonical id.
    let resolution = resolution(held, map);
    let is_own = |palace: &str| match &resolution {
        Resolution::Unnamed => palace == held.palace,
        Resolution::Accepted(id) => palace == held.palace || palace == id,
        Resolution::Refused => false,
    };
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
    // #13891: the own palace was not checked; never an empty page.
    let refused = resolution == Resolution::Refused;
    if refused || (kept.is_empty() && dropped.unattributed > 0) {
        tracing::warn!(
            refused,
            foreign = dropped.foreign,
            unattributed = dropped.unattributed,
            "#13891: memory recall could not be checked against the own palace"
        );
        return Err(UNCHECKED);
    }
    // mm-T0r (#14699): the daemon returns each palace's identity and essential
    // rows in `context`, apart from the hits; they pass the same palace rule.
    let foreign_context = hold_context(map, &is_own);
    if foreign_context > 0 {
        tracing::warn!(
            dropped = foreign_context,
            "mm-T0r: bound memory recall dropped context rows not from the requested palace"
        );
    }
    let returned = kept.len();
    // #14232: also when nothing was dropped here; the size limit of the daemon
    // can remove a ruling that the note still names.
    hold_report(map, &kept);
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

/// Keep only the `context` rows of `page` that `is_own` accepts; returns how
/// many were dropped.
///
/// Why: mm-T0r (#14699) — `memory_recall_all` returns the identity and
/// essential rows of every palace it searched in `context`. Unfiltered, a
/// bound recall held to the own palace would pass another assistant's rows.
/// What: the [`filter_page`] rule on each row: a row whose `palace_id` is not
/// an own palace, or names none, is dropped (fail closed). A page without the
/// field is not touched.
/// Test: `tests::context_rows_of_another_palace_never_reach_the_assistant`.
fn hold_context(page: &mut Map<String, Value>, is_own: &impl Fn(&str) -> bool) -> usize {
    let Some(Value::Array(rows)) = page.get_mut("context") else {
        return 0;
    };
    let before = rows.len();
    rows.retain(|row| {
        row.get("palace_id")
            .and_then(Value::as_str)
            .is_some_and(is_own)
    });
    before - rows.len()
}

/// Hold the `text_search` of `page` to the `kept` own hits (#14232).
///
/// Why: the daemon writes the report before the filter runs. It then tells the
/// assistant that another store holds a ruling, and counts rows as shown that
/// were removed.
/// What: drops `palaces` and the reason [`STORE_NOT_SEARCHED`], and keeps the
/// state, which can then only be less sure than the own store's search. Lowers
/// `shown` to the kept rows that hold the literal, and rewrites `note` to match.
/// `found` stays: it counts the searched store. A note that still speaks of another store, in words this module does
/// not know, is replaced by [`REPORT_UNREADABLE`]. A page without the field,
/// which is every page with exact lookup off, is not touched.
/// Test: `tests::no_text_about_another_palace_reaches_the_assistant`,
/// `tests::no_reason_speaks_of_another_store`,
/// `tests::shown_counts_only_the_rows_that_remain`,
/// `tests::a_note_in_unknown_words_about_another_store_is_replaced`.
fn hold_report(page: &mut Map<String, Value>, kept: &[Value]) {
    let report = match page.get_mut("text_search") {
        Some(Value::Object(report)) => report,
        // Fail closed: a report that cannot be read is not passed on.
        Some(_) => {
            page.insert("text_search".into(), json!({ "note": REPORT_UNREADABLE }));
            return;
        }
        None => return,
    };
    report.remove("palaces");
    if let Some(reasons) = report.get_mut("reasons") {
        // Fail closed: reasons that are no list are not passed on.
        let mut known = reasons.as_array().cloned().unwrap_or_default();
        known.retain(|r| r != STORE_NOT_SEARCHED);
        *reasons = Value::Array(known);
    }
    let mut note = own_note(report.get("note").and_then(Value::as_str).unwrap_or(""));
    let counts = report.get_mut("exact").and_then(Value::as_array_mut);
    for count in counts.into_iter().flatten() {
        let Some(before) = count["shown"].as_u64() else {
            continue;
        };
        let now = before.min(rows_holding(kept, &count["literal"]));
        if now == before {
            continue;
        }
        if let (Some(found), Some(literal)) = (count["found"].as_u64(), count["literal"].as_str()) {
            let verb = if found == 1 { "holds" } else { "hold" };
            let rest = format!(" shown of {found} that {verb} {literal}.");
            note = note.replacen(&format!("{before}{rest}"), &format!("{now}{rest}"), 1);
        }
        count["shown"] = json!(now);
    }
    if FOREIGN_WORDS.iter().any(|words| note.contains(words)) {
        note = REPORT_UNREADABLE.to_string();
    }
    report.insert("note".into(), json!(note));
}

/// `note` without the sentence about rulings of another store.
///
/// What: trusty-memory (`engine/retrieval/exact/note.rs`) puts that sentence
/// after the counts; only the one on skipped literals can follow it. A literal
/// may hold a full stop, so the sentence ends there and not at the first one.
fn own_note(note: &str) -> String {
    let Some((own, ruling)) = note.split_once(RULING_ELSEWHERE) else {
        return note.to_string();
    };
    let skipped = ruling.rfind(NOT_LOOKED_UP).map_or("", |at| &ruling[at..]);
    format!("{}{skipped}", own.trim_end()).trim().to_string()
}

/// How many of `kept` hold `literal`. A replaced row is never counted as found,
/// so it is not counted here.
fn rows_holding(kept: &[Value], literal: &Value) -> u64 {
    let holds = |row: &&Value| {
        let held = row.get("exact_match").and_then(Value::as_array);
        row.get("superseded").is_none()
            && held.into_iter().flatten().any(|m| &m["literal"] == literal)
    };
    kept.iter().filter(holds).count() as u64
}

// #13549: kept out of `ask/tests/` so it adds no line to that module's list.
#[cfg(test)]
#[path = "own_hits_tests.rs"]
mod tests;
