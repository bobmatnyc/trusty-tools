//! What a recall hit shows its caller — the tag view and the score floor
//! (owner ruling 2026-09-14, token savings).
//!
//! Why: every drawer this daemon writes carries roughly four `creator:*`
//! attribution tags (client, version, source, cwd), and `memory_recall`
//! returned all of them on every hit — so most of a recall response's `tags`
//! bytes were provenance no caller reads. Separately, the L2 lane returns
//! loosely related drawers in the 0.38-0.46 band alongside relevant ones, and
//! the caller had no way to decline them: `top_k` is a count, not a relevance
//! bar. Both are projection concerns, not storage ones — the attribution stays
//! in redb and stays queryable through `memory_list` and the `tag` filter.
//! What: [`include_creator_tags_arg`] and [`min_score_arg`] parse the two new
//! optional arguments, [`apply_score_floor`] drops below-floor query-scored
//! hits before the `top_k` cut and reports how many it removed, and
//! [`project_tags`] hides the `creator:*` namespace using the same
//! [`crate::attribution::is_creator_tag`] predicate the prompt-context renderer
//! already filters with. [`serialize_recall`] applies both. #13536:
//! [`attribute_hits`] names each hit's source palace, and [`serialize_recall`]
//! writes it as `palace_id` on every row.
//! Test: `tools::tests::recall_projection_tests`.

use crate::engine::decay::DecayConfig;
use crate::engine::palace::Drawer;
use crate::engine::retrieval::RecallResult;
use anyhow::{Result, anyhow};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

use super::recall_rulings::RulingsDegraded;

/// The lowest recall layer a `min_score` floor is allowed to drop a hit from.
///
/// Why: L0 (palace identity) and L1 (essential drawers) are the palace's
/// always-on grounding rather than search results. `retrieval::layers` scores
/// L0 at a flat 1.0 and L1 by importance, so neither number is a similarity and
/// comparing it to a relevance floor would strip the caller's baseline context
/// on a threshold that never described it. Layers 2 and up (L2 semantic, L3
/// deep HNSW, L4 lexical) are all query-relevance scores, so the floor covers
/// every one of them.
/// What: `2`, the first query-scored layer.
/// Test: `score_floor_keeps_identity_and_essential_layers`.
pub(crate) const FIRST_FILTERABLE_LAYER: u8 = 2;

/// The access facts a drawer row shows its caller (#9881).
///
/// Why: recall records an access on each served hit, but no response showed
/// the count or the rank boost it earns, so a used drawer looked like an
/// unused one.
/// What: `access_count`, `accumulated_boost` (under the default decay config,
/// the one every palace handle uses) and `last_accessed_at` (RFC 3339 or
/// `null`). A recall row shows the count as of before its own access.
/// Test: `recall_and_list_responses_expose_access_count_and_boost`.
pub(crate) fn access_fields(drawer: &Drawer) -> Value {
    json!({
        "access_count": drawer.access_count,
        "accumulated_boost": drawer.accumulated_boost(&DecayConfig::default()),
        "last_accessed_at": drawer.last_accessed_at.map(|t| t.to_rfc3339()),
    })
}

/// Merge [`access_fields`] into the JSON object `row`.
pub(crate) fn with_access(mut row: Value, drawer: &Drawer) -> Value {
    if let (Some(obj), Value::Object(extra)) = (row.as_object_mut(), access_fields(drawer)) {
        obj.extend(extra);
    }
    row
}

/// One drawer's fields as `memory_list` and `memory.drawer_get` show them.
///
/// Why (#13438): the listing and the read-by-id must describe a drawer the
/// same way, so the projection lives once.
/// What: id, content, importance, tags (creator tags kept, the retirement
/// marker hidden, #10609), created_at, drawer_type, expires_at, fact_key
/// (#9340), plus [`access_fields`]. `memory_list` adds its `verify` field.
/// Test: `a_stored_drawer_is_found_with_its_fields`,
/// `memory_list_reports_a_slotted_drawers_fact_key`.
pub(crate) fn drawer_row(d: &Drawer) -> Value {
    with_access(
        json!({
            "drawer_id": d.id.to_string(),
            "content": d.content(),
            "importance": d.importance,
            "tags": project_tags(&d.tags, true),
            "created_at": d.created_at.to_rfc3339(),
            "drawer_type": d.drawer_type.as_str(),
            "expires_at": d.expires_at.map(|t| t.to_rfc3339()),
            "fact_key": d.fact_key,
        }),
        d,
    )
}

/// The projection facts a recall response carries beyond its hits.
///
/// Why: `serialize_recall` needs to know whether to show attribution tags, how
/// many hits the floor removed, and which user-scope rulings palaces failed.
/// Passing them as one value keeps the serializer's signature readable and
/// keeps the facts travelling together from the handler that computed them.
/// What: a plain data carrier; no defaults, so each handler states every field.
/// Test: `tools::tests::recall_projection_tests`.
pub(crate) struct RecallProjection {
    /// `true` when the caller explicitly asked for the `creator:*` tags back.
    pub include_creator_tags: bool,
    /// How many hits [`apply_score_floor`] removed, reported to the caller so
    /// filtering is visible rather than inferred from a short result list.
    pub dropped_below_floor: usize,
    /// #9143: rulings palaces that contributed nothing, and why. Serialized
    /// as `rulings_degraded` only when non-empty, so a recall with the leg
    /// unset or healthy keeps its pre-#9143 envelope byte for byte.
    pub rulings_degraded: Vec<RulingsDegraded>,
}

/// Read the optional `include_creator_tags` argument.
///
/// Why: attribution is hidden by default, so a caller who wants it must say so
/// — the opposite default would put the pre-ruling byte cost back on everyone.
/// What: `args["include_creator_tags"]` as a bool; anything absent or
/// non-boolean is `false`.
/// Test: `creator_tags_are_hidden_by_default`,
/// `creator_tags_come_back_when_the_flag_is_set`.
pub(crate) fn include_creator_tags_arg(args: &Value) -> bool {
    args.get("include_creator_tags")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

/// Read the optional `min_score` floor, rejecting a present non-numeric value.
///
/// Why: absent means no floor, which is what every caller written before this
/// argument existed gets. A PRESENT but non-numeric value is a different thing
/// and must not collapse into the same answer: silently treating `"0.4"` as
/// "no floor" returns an unfiltered result set alongside
/// `dropped_below_floor: 0`, which reads as "nothing was below the floor" — a
/// caller cannot tell a floor that matched everything from a floor that never
/// ran. Failing open on an argument whose whole job is to exclude is the worst
/// available default, so this errors instead.
/// What: `None` when the key is absent or `null`. `Some` for a JSON number.
/// Anything else — a string, a bool, an array — is an error naming `tool`, with
/// no string-to-number coercion: `"0.4"` is rejected, not parsed. No finiteness
/// guard is needed; JSON has no NaN or infinity literal, so `as_f64` on a JSON
/// number is always finite.
/// Test: `min_score_arg_is_absent_by_default`,
/// `min_score_arg_rejects_a_non_numeric_value`,
/// `min_score_arg_rejects_a_numeric_string`.
pub(crate) fn min_score_arg(args: &Value, tool: &str) -> Result<Option<f32>> {
    match args.get("min_score") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => match v.as_f64() {
            Some(f) => Ok(Some(f as f32)),
            None => Err(anyhow!(
                "{tool}: 'min_score' must be a number, got {v} — \
                 a quoted value is not coerced; omit it for no floor"
            )),
        },
    }
}

/// How many candidates a lane should return so the floor has room to work.
///
/// Why: the retrieval lanes truncate to the `top_k` they are handed, so
/// applying the floor to exactly `top_k` candidates means a below-floor hit
/// inside that window is dropped with nothing to backfill it — the caller asked
/// for 10 and gets 6, having paid a slot for each of the 4 removed. Asking the
/// lane for a wider window first is what lets the floor discard and still fill
/// `top_k`. It is a mitigation, not a guarantee: a corpus with fewer than
/// `top_k` qualifying drawers still returns fewer, and no window makes that
/// untrue.
/// What: `top_k` unchanged when no floor is set — an unfiltered recall must not
/// pay for candidates it will never drop. With a floor, `top_k * 4` capped at
/// [`MAX_CANDIDATE_WINDOW`], which bounds the extra HNSW and BM25 work a large
/// `top_k` would otherwise multiply.
/// Test: `candidate_window_is_top_k_without_a_floor`,
/// `candidate_window_widens_and_caps_with_a_floor`,
/// `a_widened_window_fills_top_k_after_the_floor`.
pub(crate) fn candidate_window(top_k: usize, min_score: Option<f32>) -> usize {
    match min_score {
        None => top_k,
        Some(_) => top_k.saturating_mul(CANDIDATE_WINDOW_FACTOR).min(
            MAX_CANDIDATE_WINDOW.max(top_k), // never ask for less than the caller wanted
        ),
    }
}

/// How much wider than `top_k` a floored recall fetches.
const CANDIDATE_WINDOW_FACTOR: usize = 4;

/// Ceiling on the widened candidate window.
///
/// Why: the widening is bounded work, not proportional work — without a cap a
/// `top_k` of 500 would ask both the HNSW lane and BM25 for 2000 candidates per
/// call. 200 covers every realistic `top_k` (the default is 10, so the factor
/// applies unclipped below 50) while keeping the worst case fixed.
/// What: the upper bound [`candidate_window`] clamps to, except that a `top_k`
/// already above it is never reduced.
/// Test: `candidate_window_widens_and_caps_with_a_floor`.
pub(crate) const MAX_CANDIDATE_WINDOW: usize = 200;

/// Drop query-scored hits below `min_score`, then cut to `top_k`.
///
/// Why (owner ruling 2026-09-14): the L2 band that prompted this returns
/// loosely related drawers at 0.38-0.46 next to relevant ones, and a caller
/// that only wants strong matches could previously only shrink `top_k` — which
/// discards good hits and bad ones alike. Filtering before the `top_k` cut is
/// the ordering that matters: cutting first would let a below-floor hit consume
/// a slot and then vanish, so the caller pays for it twice.
/// What: with `min_score` set, removes every hit at [`FIRST_FILTERABLE_LAYER`]
/// or above whose score is below the floor, counting the removals; L0/L1 are
/// never examined. Then truncates to `top_k` — this function owns the
/// `len() <= top_k` postcondition rather than inheriting it from whichever lane
/// produced `results`. Returns the number of hits the floor removed; `0` when
/// `min_score` is `None`.
///
/// `results` is expected to be the [`candidate_window`]-sized set, not a
/// `top_k`-sized one: the removals are backfilled only from candidates the lane
/// was actually asked for. Fewer than `top_k` still comes back when the widened
/// window itself holds fewer qualifying drawers, which no window can fix.
/// Test: `score_floor_drops_below_and_keeps_above`,
/// `score_floor_keeps_identity_and_essential_layers`,
/// `score_floor_applies_before_top_k`,
/// `a_widened_window_fills_top_k_after_the_floor`.
pub(crate) fn apply_score_floor(
    results: &mut Vec<RecallResult>,
    min_score: Option<f32>,
    top_k: usize,
) -> usize {
    let dropped = match min_score {
        None => 0,
        Some(floor) => {
            let before = results.len();
            results.retain(|r| r.layer < FIRST_FILTERABLE_LAYER || r.score >= floor);
            before - results.len()
        }
    };
    results.truncate(top_k);
    dropped
}

/// The tag list a recall hit shows, with `creator:*` hidden by default.
///
/// Why: see the module doc — provenance dominated the `tags` array on every
/// hit. Reusing [`crate::attribution::is_creator_tag`] rather than re-spelling
/// the prefix keeps this projection in lock-step with the TUI, dashboard and
/// prompt-context renderers that already hide the same namespace.
/// What: borrows from `tags` and filters; nothing is copied and nothing is
/// removed from storage. `include_creator_tags` returns the stored creator tags
/// too. The retirement marker (`superseded-by:*`, #10609) is hidden either way:
/// a historical search reports it as `superseded_by`, so the raw tag is noise.
/// Test: `creator_tags_are_hidden_by_default`,
/// `creator_tags_come_back_when_the_flag_is_set`,
/// `the_retirement_marker_is_never_shown_as_a_tag`.
pub(crate) fn project_tags(tags: &[String], include_creator_tags: bool) -> Vec<&str> {
    tags.iter()
        .map(String::as_str)
        .filter(|t| include_creator_tags || !crate::attribution::is_creator_tag(t))
        .filter(|t| !crate::engine::retired_marker::is_retirement_tag(t))
        .collect()
}

/// One recall hit paired with the palace that holds it (#13536).
///
/// Why: a folded ruling and an own hit looked the same on the wire, so a
/// caller that must refuse foreign drawers had nothing to check (#13523).
/// [`serialize_recall`] takes only this type, so a row without a palace
/// cannot be built.
/// What: the hit and its non-empty source palace id. Built by
/// [`attribute_hits`] on the recall path.
/// Test: `a_folded_ruling_names_its_source_palace_and_own_hits_the_target`.
pub(crate) struct AttributedHit {
    /// The palace the drawer was read from; never empty.
    pub palace_id: String,
    /// The hit as the recall cut left it.
    pub result: RecallResult,
}

/// Name each hit's source palace from positive evidence only (#13536).
///
/// Why: labelling a folded ruling with the target palace would make a foreign
/// drawer pass a caller's own-palace check, which is the failure #13523 is
/// about. So no hit is labelled by default.
/// What: a hit in `owners` with a non-empty palace names that palace; a hit in
/// `own` names `target`. Any other hit is dropped and logged at error level:
/// it fails closed rather than ship with a guessed palace. Order is kept.
/// Test: `a_hit_with_no_provenance_is_dropped_not_labelled_the_target`,
/// `a_folded_ruling_names_its_source_palace_and_own_hits_the_target`.
pub(crate) fn attribute_hits(
    target: &str,
    results: Vec<RecallResult>,
    own: &HashSet<Uuid>,
    owners: &HashMap<Uuid, String>,
) -> Vec<AttributedHit> {
    let mut hits = Vec::with_capacity(results.len());
    for result in results {
        let id = result.drawer.id;
        let palace_id = match owners.get(&id) {
            Some(owner) if !owner.is_empty() => owner.clone(),
            None if own.contains(&id) => target.to_string(),
            // #13536: fail closed — never guess the target palace.
            _ => {
                tracing::error!(
                    palace = %target,
                    drawer = %id,
                    "#13536: recall hit has no source palace; dropped from the response"
                );
                continue;
            }
        };
        hits.push(AttributedHit { palace_id, result });
    }
    hits
}

/// Serialize `recall` results into a JSON shape the MCP client can render.
///
/// Why: the one place `memory_recall` and `memory_recall_deep` turn hits into
/// wire bytes, so the tag projection and the floor's `dropped_below_floor`
/// count land on both tools by construction rather than by two edits that can
/// drift. Moved here from `tools::bm25` (owner ruling 2026-09-14) — the
/// lexical lane was never its subject.
/// What: one object per hit with its `palace_id` (#13536) and the drawer's
/// fields hoisted, `tags` narrowed by [`project_tags`], wrapped in the
/// `palace`/`query` envelope. Taking [`AttributedHit`]s means every row has a
/// palace, and the `max_bytes` fold measures rows that already carry it.
/// `dropped_below_floor` is always present, so `0` states "the floor removed
/// nothing" rather than leaving the caller to guess from a missing key.
/// `rulings_degraded` is the opposite: present only when a rulings palace
/// failed, so clients written before #9143 see no new key.
/// Test: `recall_response_reports_the_dropped_count`,
/// `creator_tags_are_hidden_by_default`,
/// `an_absent_rulings_palace_degrades_and_is_not_retried_at_once`,
/// `a_truncated_recall_keeps_palace_id_on_every_kept_hit`.
pub(crate) fn serialize_recall(
    palace: &str,
    query: &str,
    hits: Vec<AttributedHit>,
    projection: &RecallProjection,
) -> Value {
    let creator_tags = projection.include_creator_tags;
    let payload: Vec<Value> = hits
        .iter()
        .map(|hit| recall_row(&hit.palace_id, &hit.result, creator_tags))
        .collect();
    let mut envelope = json!({
        "palace": palace,
        "query": query,
        "results": payload,
        "dropped_below_floor": projection.dropped_below_floor,
    });
    // #9143: absent when empty, so existing clients see no new field.
    if !projection.rulings_degraded.is_empty() {
        envelope["rulings_degraded"] = json!(projection.rulings_degraded);
    }
    envelope
}

/// One recall row: the hit's palace and the drawer's fields hoisted.
fn recall_row(palace_id: &str, r: &RecallResult, include_creator_tags: bool) -> Value {
    with_access(
        json!({
            "palace_id": palace_id,
            "drawer_id": r.drawer.id.to_string(),
            "content":   r.drawer.content(),
            "score":     r.score,
            "layer":     r.layer,
            "tags":      project_tags(&r.drawer.tags, include_creator_tags),
            "importance": r.drawer.importance,
            "drawer_type": r.drawer.drawer_type.as_str(),
        }),
        &r.drawer,
    )
}

/// The `context` array of a single-palace recall: its L0/L1 rows.
///
/// Why: Bob's ruling (mm-T0r, refs #14699) — `top_k` counts query matches
/// only, and the identity and essential rows are still delivered, apart from
/// the matches, so a caller that asked for one result gets the matching
/// memory in `results`.
/// What: one row per context hit, in the `results` row shape, labelled with
/// `target`, the palace searched: L0 and L1 come only from it.
/// Test: `a_top_k_one_recall_returns_the_matched_drawer_on_both_tools`.
pub(crate) fn serialize_context(
    target: &str,
    context: &[RecallResult],
    include_creator_tags: bool,
) -> Value {
    let rows: Vec<Value> = context
        .iter()
        .map(|r| recall_row(target, r, include_creator_tags))
        .collect();
    json!(rows)
}
