//! Recall handlers for the trusty-memory MCP surface.
//!
//! Why: `memory_ops.rs` held the whole `memory_*` family and crossed the
//! 500-SLOC production cap when the recall projection landed (owner ruling
//! 2026-09-14). Recall is the natural cut: the three read handlers
//! (`memory_recall`, `memory_recall_deep`, `memory_recall_all`) and the lane
//! helpers only they use form a closed group, leaving `memory_ops.rs` with the
//! write/list/forget family.
//! What: `handle_memory_recall`, `handle_memory_recall_deep`,
//! `handle_memory_recall_all`, and their private helpers, moved verbatim except
//! for `recall_scope`, which widened to `pub(crate)` because `memory_list`
//! shares it. Response shaping lives next door in
//! [`super::recall_projection`]. #8246/#9143: every handler fetches a
//! [`ranking_window`] of candidates, demotes stale snapshots
//! ([`super::recall_rank`]) and only then cuts to `top_k`; the single-palace
//! handlers' ready path also merges user-scope rulings
//! ([`super::recall_rulings`]) and reports failed rulings palaces.
//! Test: `dispatch_recall_room_filter_scopes_results` in `tools::tests`;
//! `stdio_serve_recall_all_bounded`; `tests/recall_query_discrimination.rs`.

use crate::engine::palace::{Drawer, RoomType};
use crate::engine::retrieval::{
    CrossPalaceRecall, CrossPalaceResult, ExactContext, ExactPalaces, PalaceHandle, RecallResult,
    RecallScope, SurfaceQuery, exact_lookup_configured, keep_matches, keep_matches_by,
    recall_window, recall_window_cold, split_context,
};
use crate::{AppState, DaemonReadiness};
use anyhow::{Context, Result, anyhow};
use serde_json::{Value, json};

use uuid::Uuid;

use crate::service::recall_stream::{RecallAllScope, recall_all_scoped};

use super::bm25::{bm25_live_hits, bm25_search_optional};
// #14232: exact matches in the final cut and in the response.
use super::recall_exact::{
    AcrossSearch, cut, fuse_uncut, literals_arg, report_exact, weigh_holders,
};
use super::recall_open::open_for_recall;
// #6318: the read tools below fall back to a palace index instead of erroring
// when the caller names no palace and the server has no default.
use super::palace_index::{PalaceScope, resolve_palace_or_index};
// #8246 / #9143: typed temporal ranking and the user-scope rulings leg.
use super::recall_rank::{demote_stale_snapshots, ranking_window};
// #9881: the served hits record an access in their owning palace.
use super::recall_access::{ServedHits, record_served_across};
use super::recall_rulings::{RulingsFold, RulingsQuestion, fetch_user_rulings, fold_rulings};
use super::recall_rulings_floor::apply_rulings_floor;
// #9421: drawers superseded through a `superseded_by` edge rank below their
// replacements on every recall path.
use super::recall_supersede::{SupersessionLookup, supersessions_for};
// #10609 (ADR-0074, D83): superseded drawers are excluded unless the caller
// asks for a historical search.
use super::recall_supersede_view::{annotate_response, include_superseded_arg, settle_superseded};
// Owner ruling 2026-09-14: the recall projection — creator-tag hiding and the
// optional `min_score` floor — applies to every recall response this file emits.
use super::recall_projection::{
    FIRST_FILTERABLE_LAYER, RecallProjection, apply_score_floor, attribute_hits,
    include_creator_tags_arg, min_score_arg, project_tags, serialize_context, serialize_recall,
    with_access,
};
use super::wing_ops::resolve_wing_arg;

/// Whether a recall may use the vector lane, or must take the degraded
/// L0/L1 + BM25 fallback.
///
/// Why (#4836): the degraded fallback ignores the query except through an
/// optional BM25 lane, so taking it when the embedder is in fact live makes
/// `memory_recall` answer every query with the same drawers — which is what it
/// did for the whole life of any daemon whose startup warm-up failed once. The
/// readiness latch alone cannot be trusted for this decision: a recall that
/// degrades never calls [`AppState::embedder`], so it can never observe the
/// recovery that would clear the latch. Asking the embedder cell directly
/// breaks that deadlock, and costs one atomic load.
/// What: `true` when readiness is `Ready`, or when the shared embedder is
/// already initialised regardless of the latch. Never triggers a cold init, so
/// issue #1970's "never block a recall on embedder warm-up" guarantee holds.
/// Test: `different_queries_return_different_drawers`,
/// `deep_recall_also_discriminates_by_query` (tests/recall_query_discrimination.rs)
/// — both drive recall with a live embedder behind a stranded `Warming` latch.
pub(crate) fn vector_lane_available(state: &AppState) -> bool {
    state.readiness() != DaemonReadiness::Warming
        || crate::engine::retrieval::shared_embedder_initialized()
}

/// Degraded-embedder recall fallback (issue #1970): L0/L1 + BM25 only.
///
/// Why: mirrors trusty-search's staged-pipeline degradation — rather than
/// blocking/erroring while the shared embedder cold-inits, every recall
/// variant should return identity + essential drawers plus whatever the
/// BM25 lexical lane can resolve, with the semantic (vector) layer simply
/// omitted until the embedder warms up.
/// What: seeds the result set with `retrieve_l0_l1`, joins the optional BM25
/// lane (query runs regardless of embedder state — BM25 has no embedder
/// dependency), hydrates any BM25-only hits via `bm25_live_hits` (#9390: which
/// refills past expired slots), merges them through `dedup_extend` (a hit on
/// an L1 drawer replaces its layer-1 copy, #9719), re-sorts by score
/// descending, and truncates to `top_k`.
/// ADR-0027 T7: `room` scopes the lexical lane here for the same reason it
/// scopes L2/L3 — a caller who narrowed to one room must never be handed
/// another room's drawer just because the daemon happened to be warming. L1
/// takes a wing scope but not a room scope, matching `retrieval::recall_scoped`
/// (#9719).
/// #5036: the palace is read off `handle`, never passed in. This is the one
/// path where the lexical lane is the ONLY lane, so keying it on a caller's
/// slug — which `open_palace` may have redirected through an alias — searched a
/// socket the backfill never writes and left the caller with L0/L1 alone.
/// Taking no `palace` parameter makes that disagreement unrepresentable.
/// Test: `recall_degrades_to_l0_l1_when_the_embedder_is_genuinely_cold`,
/// `recall_deep_degrades_to_l0_l1_when_the_embedder_is_genuinely_cold`,
/// `bm25_alias_recall.rs::an_aliased_recall_reads_the_corpus_the_backfill_wrote`,
/// `recall_returns_the_live_slot_past_twenty_expired_ones_while_warming`,
/// `a_warming_lane_hit_replaces_its_l1_copy`,
/// `warming_recall_never_serves_a_prompts_drawer`.
async fn recall_without_embedder(
    state: &AppState,
    handle: &crate::engine::retrieval::PalaceHandle,
    query: &str,
    scope: &RecallScope,
    top_k: usize,
) -> Vec<crate::engine::retrieval::RecallResult> {
    // #9719: the live L1 follows the wing scope, as on the ready path.
    let mut results = crate::engine::retrieval::retrieve_l0_l1_scoped(handle, scope);
    // ADR-0027 T7 filtered this lane by room; T9 (#4809) widens it to the whole
    // scope so a WING-scoped recall issued while the embedder is warming is
    // filtered too. Without that, the warming path would return unscoped
    // results — a scope boundary failing open, which is a leak, not a
    // degraded result.
    // #9389: the gate also leaves out the write-only rooms.
    let gate = scope.gate(&handle.kg);
    // #9390: refilled past expired slots, which ADR-0028 D6 never deletes.
    let admits = |d: &Drawer| gate.admits(d.room_id);
    if let Some(bm25_hits) = bm25_live_hits(state, handle, query, top_k, admits).await {
        // #9719: a lane hit replaces its L1 copy, as on the ready path.
        crate::engine::retrieval::dedup_extend(&mut results, bm25_hits);
    }
    results.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    // mm-T0r: `top_k` counts the lane hits; the L0/L1 rows take no slot.
    keep_matches(&mut results, top_k);
    results
}

/// The optional `room` scope on a recall call.
///
/// Why (ADR-0027 T7 / #4806): `retrieve_l2` has enforced a room filter since
/// #3274, but the MCP recall schema never carried the argument, so room-scoped
/// recall was reachable only through `memory_list` or the HTTP `/recall` route.
/// Parsing it in one helper keeps `memory_recall` and `memory_recall_deep`
/// from drifting into two spellings of the same option (ADR-0027 D4.1).
/// What: `RoomType::parse` over `args["room"]`; `None` means every room.
/// Test: `dispatch_recall_room_filter_scopes_results`.
fn recall_room_filter(args: &Value) -> Option<RoomType> {
    args.get("room")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(RoomType::parse)
}

/// Combine the optional `room` (T7) and `wing` (T9) arguments into one scope.
///
/// Why (ADR-0027 #4806 + #4809): a room is a topic and a wing is an owner, so
/// the two arguments are different axes and every read path must agree on what
/// they mean together. Resolving them in ONE helper is what keeps
/// `memory_recall`, `memory_recall_deep`, and `memory_list` from drifting into
/// three spellings of the same option (ADR-0027 D4.1).
/// What: `RecallScope::Wing` when `wing` is present, `RecallScope::Room` when
/// only `room` is, `RecallScope::All` when neither. Supplying BOTH is an error
/// — "that topic inside that scope" is a real query this ticket does not
/// implement, and honouring one while dropping the other is exactly the
/// invisible failure ADR-0027 exists to remove. An unknown wing errors here
/// too, via `resolve_wing_arg`.
/// Test: `recall_rejects_wing_and_room_together`,
/// `recall_rejects_an_unknown_wing`.
pub(crate) fn recall_scope(handle: &PalaceHandle, args: &Value, tool: &str) -> Result<RecallScope> {
    let room = recall_room_filter(args);
    match resolve_wing_arg(handle, args, tool)? {
        Some(wing_id) => {
            if room.is_some() {
                return Err(anyhow!(
                    "{tool}: 'wing' and 'room' together are not supported yet — \
                     pass one or the other"
                ));
            }
            Ok(RecallScope::Wing(wing_id))
        }
        None => Ok(RecallScope::from_room_filter(room)),
    }
}

pub(crate) async fn handle_memory_recall(state: &AppState, args: Value) -> Result<Value> {
    recall_one_palace(state, args, "memory_recall", false).await
}

pub(crate) async fn handle_memory_recall_deep(state: &AppState, args: Value) -> Result<Value> {
    recall_one_palace(state, args, "memory_recall_deep", true).await
}

/// `memory_recall` and `memory_recall_deep`, which differ in the vector lane.
///
/// Why: one body, so the options, the scope, the rulings leg, the demotion and
/// the exact matches (#14232) cannot drift apart between the two tools
/// (ADR-0027 D4.1).
/// Test: `dispatch_recall_room_filter_scopes_results`,
/// `n1_the_holder_of_a_number_is_first_on_every_surface`.
async fn recall_one_palace(state: &AppState, args: Value, tool: &str, deep: bool) -> Result<Value> {
    // #6318: no palace and no default is answered with an index, not an error.
    let palace = match resolve_palace_or_index(state, &args, tool).await? {
        PalaceScope::Palace(p) => p,
        PalaceScope::Index(index) => return Ok(index),
    };
    let query = args
        .get("query")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("{tool}: missing 'query'"))?;
    let top_k = args.get("top_k").and_then(|v| v.as_u64()).unwrap_or(10) as usize;
    // Owner ruling 2026-09-14: both projection arguments are read once, here,
    // so the warming short-circuit below and the fused path answer identically.
    let include_creator_tags = include_creator_tags_arg(&args);
    let include_superseded = include_superseded_arg(&args);
    let min_score = min_score_arg(&args, tool)?;
    // #14232: literals the caller read from a longer text than `query`.
    let literals = literals_arg(&args, tool)?;
    // A floored recall asks the lanes for a wider candidate set, so hits the
    // floor removes are backfilled instead of leaving the caller short.
    // #8246: and every recall fetches about 2 * top_k, so demotion can lift a
    // hit from just past the cut.
    let fetch_k = ranking_window(top_k, min_score);
    // mm-T0r: a recall the scope gate sequences reports whether a query match
    // cleared the floor (`scope::SCOPE_QUERY_HIT`); everything the caller sees
    // is computed exactly as for any other recall.
    let sequenced = crate::scope::tagged_session(&args).is_some();

    // #11255: off the worker, bounded; a slow open answers `PalaceOpening`.
    let handle = open_for_recall(state, &palace).await?;
    // ADR-0027 T7 + T9: resolved BEFORE the warming short-circuit below, so a
    // wing- or room-scoped recall is filtered on every path. Resolving it after
    // that early return would let a scoped recall issued during embedder warmup
    // come back unfiltered.
    let scope = recall_scope(&handle, &args, tool)?;
    let mut cut = RecallCut::new(top_k, min_score, include_creator_tags, include_superseded);
    cut.report_query_hit = sequenced;
    let search = SurfaceQuery {
        query,
        literals: literals.as_deref(),
        scope: &scope,
        window: fetch_k,
        deep,
        include_superseded,
    };

    // Issue #1970: while the embedder is still warming up, return BM25 +
    // L0/L1 results immediately instead of blocking/erroring on embedder
    // state.
    // #4836: gate on the embedder's real state, not the readiness latch alone —
    // this fallback ignores the query, so entering it while the embedder is live
    // makes every query return the same drawers.
    // mm-T0r (Bob's ruling): `top_k` counts query matches only. The L0/L1
    // rows are set aside as `context` straight after the lanes, so no fusion,
    // floor or cut below counts them, and the response shows them apart.
    let (results, context, fold, exact) = if !vector_lane_available(state) {
        let results = recall_without_embedder(state, &handle, query, &scope, fetch_k).await;
        // #14232: the text scan needs no embedder, so it runs here too.
        let (results, exact) = recall_window_cold(&handle, &search, results).await;
        let (results, context) = split_context(results);
        // #8246: stale snapshots rank below current facts on every path. No
        // rulings leg here: it needs the embedder this path is waiting for.
        // #13536: no leg ran, so every hit is an own hit.
        let fold = RulingsFold::unfolded(&results);
        (results, context, fold, exact)
    } else {
        let embedder = state.embedder().await?;
        // Issue #156: when the BM25 lane is enabled, run it in parallel
        // with the vector recall and RRF-fuse the two ranked lists.
        // When the daemon is unavailable or the env var is unset, the
        // helper returns `None` and we return the vector-only results.
        // ADR-0027 T7: the BM25 lane needs no scope filter of its own here —
        // `fuse_bm25_into_recall` only *boosts* drawers already present in the
        // vector list (it never appends BM25-only hits), and that list is
        // already scoped. The warming path above hydrates BM25-only hits,
        // which is why it filters explicitly.
        let vector_fut = recall_window(&handle, embedder.as_ref(), &search);
        // #5036: key the lexical lane on the RESOLVED palace id. `open_palace`
        // follows aliases, so the requested slug can address a different palace
        // than the vector lane just searched.
        let bm25_fut = bm25_search_optional(state, handle.id.as_str(), query, fetch_k);
        // #9143: the rulings leg runs beside the project lanes, bounded.
        let question = RulingsQuestion {
            query,
            exact: handle.exact_lookup_enabled(),
            literals: literals.as_deref(),
        };
        let rulings_fut =
            fetch_user_rulings(state, &handle.id, embedder.clone(), question, &scope, top_k);
        let (vector_res, bm25_res, rulings) = tokio::join!(vector_fut, bm25_fut, rulings_fut);
        let (results, exact) = vector_res.context(if deep { "recall_deep" } else { "recall" })?;
        let (mut results, context) = split_context(results);
        if let Some(bm25_hits) = bm25_res {
            fuse_uncut(&mut results, &bm25_hits, fetch_k, &exact);
        }
        // #9143: user-scope rulings join at L1, after fusion so they compete on
        // the fused scale; failed rulings palaces are reported, never fatal.
        let fold = fold_rulings(&mut results, rulings, query, top_k, min_score);
        (results, context, fold, exact)
    };
    let both: Vec<RecallResult> = results.iter().chain(&context).cloned().collect();
    let sup = supersessions_for(&handle, &both).await;
    // Owner ruling 2026-09-14: the floor runs AFTER fusion — the RRF bonus is
    // part of the score the caller set a bar against, so filtering before it
    // would judge a hit on a number the response never shows.
    let (out, served) = cut.with_exact(exact).rank_and_serialize(
        &palace,
        handle.id.as_str(),
        query,
        (results, context),
        fold,
        sup,
    );
    served.record(state, &handle); // #9881
    Ok(out)
}

/// The caller's cut for a single-palace recall: count, floor and tag view.
///
/// Why: both single-palace handlers, on both their paths, end the same way;
/// one tail keeps demotion ahead of the floor and the cut on all four.
/// Test: `demotion_applies_on_every_recall_surface`.
struct RecallCut {
    top_k: usize,
    min_score: Option<f32>,
    include_creator_tags: bool,
    /// #10609: a historical search keeps superseded drawers, tagged.
    include_superseded: bool,
    /// #14232: the exact matches; the default is exact lookup switched off.
    exact: ExactContext,
    /// mm-T0r: put [`crate::scope::SCOPE_QUERY_HIT`] on the response.
    report_query_hit: bool,
}

impl RecallCut {
    fn new(
        top_k: usize,
        min_score: Option<f32>,
        include_creator_tags: bool,
        include_superseded: bool,
    ) -> Self {
        Self {
            top_k,
            min_score,
            include_creator_tags,
            include_superseded,
            exact: ExactContext::default(),
            report_query_hit: false,
        }
    }

    /// Give the exact matches in `exact` their place in the cut (#14232).
    fn with_exact(mut self, exact: ExactContext) -> Self {
        self.exact = exact;
        self
    }

    /// Exclude superseded drawers (#10609), demote stale snapshots (#8246) and
    /// any superseded drawer a historical search kept (#9421), lift
    /// answering rulings into reserved slots (#9143), apply the floor, cut to
    /// `top_k`, and serialize with any failed rulings palaces (#9143).
    ///
    /// `sup` holds the project palace's edges; the rulings palaces' own edges
    /// arrive in `rulings.superseded` and join it here (#9421). A superseded
    /// ruling keeps its demoted score rank but loses its reserved slot.
    /// #9881: also returns the [`ServedHits`] the response carries, for the
    /// caller to record as accesses.
    /// #13536: `target` is the resolved id of the palace searched; each kept
    /// hit is labelled with it or with its rulings palace (`attribute_hits`).
    /// #13550: the envelope carries it as `resolved_palace`, beside `palace`,
    /// the name the caller sent, so a caller using an alias knows its own hits.
    /// #14232: exact matches are weighed like the hits, placed by the last cut,
    /// marked on their rows and counted in `text_search`.
    /// Test: `the_rulings_floor_never_lifts_a_superseded_ruling_above_its_replacement`,
    /// `a_superseded_ruling_from_a_rulings_palace_ranks_below_its_replacement`,
    /// `a_folded_ruling_names_its_source_palace_and_own_hits_the_target`,
    /// `recall_and_deep_recall_name_the_resolved_palace`.
    fn rank_and_serialize(
        mut self,
        palace: &str,
        target: &str,
        query: &str,
        (mut results, mut context): (Vec<RecallResult>, Vec<RecallResult>),
        mut rulings: RulingsFold,
        lookup: SupersessionLookup,
    ) -> (Value, ServedHits) {
        let lookup_unverified = lookup.unverified;
        let unverified = lookup_unverified || rulings.superseded_unverified;
        let mut sup = lookup.edges;
        // #9421: a ruling superseded inside its rulings palace demotes too.
        sup.extend(std::mem::take(&mut rulings.superseded));
        let now = chrono::Utc::now();
        // #14232: the engine and this lookup agree on what was replaced.
        self.exact.share_replacements(&mut sup);
        // #10609 (ADR-0074): leave superseded drawers out before the floor and
        // the cut, unless this is a historical search.
        settle_superseded(&mut results, &mut sup, self.include_superseded);
        settle_superseded(&mut context, &mut sup, self.include_superseded);
        // #9421: a superseded ruling is no longer the standing rule, so the
        // floor never lifts it (it could land above its replacement).
        rulings.floored.retain(|id| !sup.contains_key(id));
        demote_stale_snapshots(&mut results, now, &sup);
        demote_stale_snapshots(&mut context, now, &sup);
        // #9143 AC2: after the score sort, before the floor and the cut, so
        // the reserved slots sit inside `top_k`.
        apply_rulings_floor(&mut results, &rulings.floored, self.top_k);
        // mm-T0r: judged on the match set the cut below keeps from, so a
        // lifted ruling in the one slot cannot hide a match that clears the
        // floor. The L0/L1 rows are in `context` and never count.
        let query_hit = self
            .report_query_hit
            .then(|| self.query_scored_row_clears_the_floor(&results));
        let dropped_below_floor = if self.exact.is_on() {
            weigh_holders(&mut self.exact, now, &sup);
            let kept = &rulings.floored;
            let dropped = cut(&mut results, &self.exact, self.min_score, self.top_k, kept);
            // An exact match the cut brought back is the target's own hit.
            let own = results.iter().map(|r| r.drawer.id);
            rulings.own.extend(own.filter(|id| self.exact.holds(*id)));
            dropped
        } else {
            apply_score_floor(&mut results, self.min_score, self.top_k)
        };
        // #13536: after the cut; a hit with no provenance is dropped, not
        // labelled the target.
        let hits = attribute_hits(target, results, &rulings.own, &rulings.owners);
        // #9881: classified after the cut, so only what the caller sees counts.
        let served = ServedHits::from_cut(hits.iter().map(|h| &h.result), &rulings.owners);
        let shown: Vec<Uuid> = hits.iter().map(|h| h.result.drawer.id).collect();
        // mm-T0r: a match that is also an L0/L1 row is shown once, as a match.
        context.retain(|r| !shown.contains(&r.drawer.id));
        let mut out = serialize_recall(
            palace,
            query,
            hits,
            &RecallProjection {
                include_creator_tags: self.include_creator_tags,
                dropped_below_floor,
                rulings_degraded: std::mem::take(&mut rulings.degraded),
            },
        );
        // #13550: the id own hits carry, which differs from `palace` on an alias.
        out["resolved_palace"] = json!(target);
        out["context"] = serialize_context(target, &context, self.include_creator_tags);
        annotate_response(&mut out, &sup, unverified);
        report_exact(&mut out, self.exact, &shown, lookup_unverified, &rulings);
        if let Some(hit) = query_hit {
            out[crate::scope::SCOPE_QUERY_HIT] = json!(hit);
        }
        (out, served)
    }

    /// Whether a query-scored row (layer [`FIRST_FILTERABLE_LAYER`] or up) is
    /// at or above the floor, or is an exact match, which the floor exempts.
    ///
    /// Why: mm-T0r — the hit/miss decision behind the recall widen. It reads
    /// the ranked rows before the `top_k` cut; the floor is the one the cut
    /// applies, unchanged.
    /// Test: `a_top_k_one_hit_behind_the_identity_row_does_not_widen`,
    /// `a_floored_miss_behind_the_identity_row_widens`.
    fn query_scored_row_clears_the_floor(&self, results: &[RecallResult]) -> bool {
        results.iter().any(|r| {
            r.layer >= FIRST_FILTERABLE_LAYER
                && (self.min_score.is_none_or(|floor| r.score >= floor)
                    || self.exact.holds(r.drawer.id))
        })
    }
}

/// Cross-palace counterpart of `recall_without_embedder` (issue #1970).
///
/// Why: `memory_recall_all` must degrade the same way the single-palace
/// recall handlers do — BM25 + L0/L1 per palace, no vector lane — while the
/// embedder is warming up.
/// What: runs `recall_without_embedder` against every handle, tags each hit
/// with its source palace id, then merges/re-sorts/truncates exactly like
/// `recall_across_palaces` does for the vector-backed path.
/// Test: `recall_degrades_to_l0_l1_when_the_embedder_is_genuinely_cold` and
/// `recall_deep_degrades_to_l0_l1_when_the_embedder_is_genuinely_cold` cover the
/// single-palace `recall_without_embedder` this fans out; no test drives the
/// cross-palace fan-out through a cold embedder yet.
async fn recall_all_without_embedder(
    state: &AppState,
    handles: &[std::sync::Arc<crate::engine::retrieval::PalaceHandle>],
    search: &SurfaceQuery<'_>,
) -> (Vec<CrossPalaceResult>, ExactPalaces) {
    let (query, top_k) = (search.query, search.window);
    let mut palaces = ExactPalaces::default();
    let mut merged = Vec::new();
    for handle in handles {
        let palace_id = handle.id.as_str().to_string();
        let hits = recall_without_embedder(state, handle, query, &RecallScope::All, top_k).await;
        // #14232: the text scan needs no embedder.
        let (hits, exact) = recall_window_cold(handle, search, hits).await;
        palaces.add(&palace_id, exact);
        merged.extend(hits.into_iter().map(|result| CrossPalaceResult {
            palace_id: palace_id.clone(),
            result,
        }));
    }
    merged.sort_by(|a, b| {
        b.result
            .score
            .partial_cmp(&a.result.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    // mm-T0r: `top_k` query matches; every palace's L0/L1 rows stay.
    keep_matches_by(&mut merged, top_k, |r| r.result.layer);
    (merged, palaces)
}

/// The palace set the scope gate wrote for a narrowed recall (#14699).
///
/// What: `None` when the argument is absent; only the gate sets it, after
/// removing any caller-sent copy (`scope::SCOPE_PALACES_ARG`).
fn scope_palaces(args: &Value) -> Option<Vec<String>> {
    let list = args.get(crate::scope::SCOPE_PALACES_ARG)?.as_array()?;
    Some(
        list.iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
    )
}

/// MCP `memory_recall_all`: cross-palace recall with a scope and a coverage
/// report (ADR-0071, #9299).
///
/// Why: the default searched every palace on disk by cold-opening it, and the
/// response could not say what it had missed.
/// What: parses `q`, `top_k`, `deep` and `scope` (`resident` by default,
/// `all` for the streamed walk; anything else is an error), runs
/// `recall_all_scoped`, leaves superseded drawers out unless
/// `include_superseded` (#10609), demotes stale snapshots and any superseded
/// drawer kept (#9421) in either scope, cuts to `top_k` query matches, and
/// returns `query`, `results`, `context` (the L0/L1 rows, mm-T0r) and the
/// ADR-0071 D4 coverage fields.
/// Test: `default_scope_opens_no_palace_and_keeps_the_resident_set`,
/// `open_failure_is_reported_on_every_surface`,
/// `recall_all_rejects_an_unknown_scope`,
/// `both_scopes_demote_a_superseded_drawer`.
pub(crate) async fn handle_memory_recall_all(state: &AppState, args: Value) -> Result<Value> {
    // #14699: the scope gate's palace set for a Bound caller in enforce mode.
    let narrowed = scope_palaces(&args).map(|set| state.clone().with_palace_filter(set));
    let state = narrowed.as_ref().unwrap_or(state);
    let query = args
        .get("q")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("memory_recall_all: missing 'q'"))?;
    let top_k = args.get("top_k").and_then(|v| v.as_u64()).unwrap_or(10) as usize;
    let deep = args.get("deep").and_then(|v| v.as_bool()).unwrap_or(false);
    // #9299 (ADR-0071): resident palaces by default; `scope: "all"` opens.
    let scope =
        RecallAllScope::parse(args.get("scope")).context("memory_recall_all: invalid 'scope'")?;
    // Owner ruling 2026-09-14: the fan-out builds its own payload (it carries a
    // `palace_id` the single-palace envelope has no field for), but the tag
    // projection is the same one — a cross-palace hit's provenance is no more
    // useful to a caller than a single-palace hit's. No `min_score` here: this
    // tool merges across palaces, where one floor over heterogeneous corpora
    // would mean different things per palace.
    let include_creator_tags = include_creator_tags_arg(&args);
    let include_superseded = include_superseded_arg(&args);
    // #8246: fetch about 2 * top_k so demotion can lift a hit past the cut.
    let window = ranking_window(top_k, None);

    // #9299: `recall_all_scoped` lists the palaces, skips provably empty ones
    // (#9141), and either searches the resident set or streams the estate in
    // bounded batches (#7125). A palace that fails to open is reported in the
    // coverage, not just logged.
    // Issue #1970: BM25 + L0/L1 fallback across every palace while warming.
    // #4836: gated on the embedder's real state, as the per-palace paths are.
    // #9421: each batch reads its own palaces' `superseded_by` edges while its
    // handles are open; the merged list is demoted once, below. #9299: in
    // either scope, so the resident default demotes as `scope: "all"` does.
    // #14232: the exact matches are kept beside the edges, for the same cut.
    let found = AcrossSearch::for_query(query, exact_lookup_configured());
    let everywhere = RecallScope::All;
    let search = SurfaceQuery {
        query,
        literals: None,
        scope: &everywhere,
        window,
        deep,
        include_superseded,
    };
    let outcome = if !vector_lane_available(state) {
        recall_all_scoped(state, scope, "memory_recall_all", window, |handles| {
            let found = found.clone();
            async move {
                found.expect(&handles, search.query);
                let (hits, palaces) = recall_all_without_embedder(state, &handles, &search).await;
                found.note(&handles, &hits, palaces).await;
                Ok(CrossPalaceRecall {
                    results: hits,
                    failed: Vec::new(),
                })
            }
        })
        .await?
    } else {
        // #4836: `embedder()` now yields the type-erased shared embedder
        // directly, so the local re-erasure this used to need is gone.
        let embedder = state.embedder().await?;
        recall_all_scoped(state, scope, "memory_recall_all", window, |handles| {
            let embedder = embedder.clone();
            let found = found.clone();
            async move { found.batch(&handles, &embedder, &search).await }
        })
        .await
        .context("recall_across_palaces")?
    };
    let ranked = found.rank(
        outcome.results,
        &outcome.coverage,
        include_superseded,
        top_k,
    );
    let results = &ranked.results;
    // #9881 (Q4): per owning palace. #11255: no reopen after a deadline hit.
    record_served_across(state, results, !outcome.coverage.deadline_exceeded);

    let row = |r: &CrossPalaceResult| {
        with_access(
            json!({
                "palace_id":  r.palace_id,
                "drawer_id":  r.result.drawer.id.to_string(),
                "content":    r.result.drawer.content(),
                "importance": r.result.drawer.importance,
                "tags":       project_tags(&r.result.drawer.tags, include_creator_tags),
                "score":      r.result.score,
                "layer":      r.result.layer,
                "drawer_type": r.result.drawer.drawer_type.as_str(),
            }),
            &r.result.drawer,
        )
    };
    let payload: Vec<Value> = results.iter().map(row).collect();
    // mm-T0r: the L0/L1 rows of the searched palaces, apart from the matches.
    let context: Vec<Value> = ranked.context.iter().map(row).collect();
    let mut out = serde_json::Map::new();
    out.insert("query".into(), json!(query));
    out.insert("results".into(), json!(payload));
    out.insert("context".into(), json!(context));
    // #9299 (ADR-0071 D4): scope and coverage on every response.
    outcome.coverage.insert_into(scope, &mut out);
    let mut out = Value::Object(out);
    ranked.annotate(&mut out);
    Ok(out)
}

#[cfg(test)]
#[path = "recall_ops_tests.rs"]
mod recall_ops_tests;
