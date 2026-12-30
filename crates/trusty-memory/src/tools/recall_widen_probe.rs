//! The recall-widen verdict's look past the `top_k` cut (mm-T0r, refs #14699).
//!
//! Why: a sequenced recall reports whether a query-scored row cleared the
//! floor ([`crate::scope::SCOPE_QUERY_HIT`]), and the scope gate lets the
//! session widen only after a miss. The response cannot show that on its own:
//! with a small `top_k`, the always-on L0 identity and L1 essential rows can
//! take every slot, at the engine's cap (`recall_scoped`) or at the BM25
//! fusion's (`fuse_uncut`), before the handler judges a lane row. Widening the
//! caller's window to make room changed the rows, the `dropped_below_floor`
//! count and the recall log the caller sees, so the verdict looks again here
//! instead, and nothing the caller sees changes.
//! What: [`settle_query_hit`] runs only when the response's own verdict is
//! `false`. It reads the vector lane at the caller's window with no L0/L1
//! merge and no cut, adds the BM25 bonus the response's rows got, leaves out
//! superseded drawers, applies the stale-snapshot demotion, and asks whether a
//! row meets the caller's floor. The lanes it reads write no recall log and
//! record no access. A failed look sets the verdict to `null`, which
//! `scope::outcome_of` reads as `Failed`: never a miss, so never a widen.
//! Test: `lane_rows_meet_the_floor_or_not`,
//! `a_top_k_one_hit_behind_the_identity_row_does_not_widen`,
//! `a_bm25_fused_hit_behind_the_identity_row_does_not_widen`.

use serde_json::{Value, json};

use crate::bm25_lane::BM25Hit;
use crate::engine::embed::Embedder;
use crate::engine::retrieval::{
    PalaceHandle, RecallResult, SurfaceQuery, expand_query, retrieve_l2_scoped, retrieve_l3_scoped,
};
use crate::scope::SCOPE_QUERY_HIT;

use super::bm25::fuse_bm25_into_recall;
use super::recall_projection::FIRST_FILTERABLE_LAYER;
use super::recall_rank::demote_stale_snapshots;
use super::recall_supersede::supersessions_for;
use super::recall_supersede_view::settle_superseded;

/// What the probe needs from the caller's recall besides the query.
pub(crate) struct LaneProbe<'a> {
    /// The caller's floor, unchanged.
    pub(crate) min_score: Option<f32>,
    /// A historical search keeps superseded drawers (#10609).
    pub(crate) include_superseded: bool,
    /// The BM25 hits the response's rows were fused with.
    pub(crate) bm25_hits: &'a [BM25Hit],
}

/// Settle `out`'s [`SCOPE_QUERY_HIT`] when the response's own rows say `false`.
///
/// Why/What: see the module docs. A `true` verdict, or none, is left alone.
/// Test: `a_top_k_one_hit_behind_the_identity_row_does_not_widen`.
pub(crate) async fn settle_query_hit(
    out: &mut Value,
    handle: &PalaceHandle,
    embedder: &dyn Embedder,
    search: &SurfaceQuery<'_>,
    probe: &LaneProbe<'_>,
) {
    if out.get(SCOPE_QUERY_HIT) != Some(&json!(false)) {
        return;
    }
    out[SCOPE_QUERY_HIT] = match lane_hit(handle, embedder, search, probe).await {
        Ok(hit) => json!(hit),
        Err(e) => {
            tracing::warn!(
                palace = %handle.id,
                "recall widen probe failed; the recall counts as failed, not a miss: {e:#}"
            );
            Value::Null
        }
    };
}

/// Whether the vector lane, fused and settled, holds a row at the floor.
async fn lane_hit(
    handle: &PalaceHandle,
    embedder: &dyn Embedder,
    search: &SurfaceQuery<'_>,
    probe: &LaneProbe<'_>,
) -> anyhow::Result<bool> {
    let expanded = expand_query(search.query);
    let mut lane = if search.deep {
        retrieve_l3_scoped(handle, embedder, &expanded, search.scope, search.window).await?
    } else {
        retrieve_l2_scoped(handle, embedder, &expanded, search.scope, search.window).await?
    };
    // No cut: every lane row stays a candidate.
    let keep = lane.len();
    fuse_bm25_into_recall(&mut lane, probe.bm25_hits, keep);
    let mut sup = supersessions_for(handle, &lane).await.edges;
    settle_superseded(&mut lane, &mut sup, probe.include_superseded);
    demote_stale_snapshots(&mut lane, chrono::Utc::now(), &sup);
    Ok(lane_rows_meet_the_floor(&lane, probe.min_score))
}

/// Whether a query-scored row is at or above `min_score` (any, with none).
///
/// Test: `lane_rows_meet_the_floor_or_not`.
pub(crate) fn lane_rows_meet_the_floor(lane: &[RecallResult], min_score: Option<f32>) -> bool {
    lane.iter().any(|r| {
        r.layer >= FIRST_FILTERABLE_LAYER && min_score.is_none_or(|floor| r.score >= floor)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::palace::Drawer;
    use uuid::Uuid;

    fn row(layer: u8, score: f32) -> RecallResult {
        RecallResult {
            drawer: Drawer::new(Uuid::new_v4(), "row".to_string()),
            score,
            layer,
        }
    }

    /// Why: mm-T0r — the probe's verdict is the caller's floor applied to
    /// query-scored rows only.
    /// Catches: an L0/L1 row counted, a row below the floor counted, or a
    /// floorless lane row not counted.
    /// Test: itself.
    #[test]
    fn lane_rows_meet_the_floor_or_not() {
        let lane = [row(0, 1.0), row(1, 0.9), row(2, 0.30)];
        assert!(lane_rows_meet_the_floor(&lane, None));
        assert!(lane_rows_meet_the_floor(&lane, Some(0.30)));
        assert!(!lane_rows_meet_the_floor(&lane, Some(0.31)));
        assert!(!lane_rows_meet_the_floor(&lane[..2], None));
        assert!(lane_rows_meet_the_floor(&[row(3, 0.5)], Some(0.4)));
        assert!(!lane_rows_meet_the_floor(&[], None));
    }
}
