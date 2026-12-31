//! The `superseded_by` edges of a set of drawers (#9421, #9462).
//!
//! Why: default recall leaves replaced drawers out, and exact lookup (#14232)
//! never guarantees one. Both must agree on what "replaced" means, and the
//! engine cannot reach up into the tools layer that held the rule.
//! What: [`resolved_edges`] reads the edges and keeps those whose replacement
//! is a drawer of the palace.
//! Test: `an_edge_to_a_missing_drawer_demotes_nothing`,
//! `an_unverifiable_replacement_demotes_nothing`.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use uuid::Uuid;

use super::handle::PalaceHandle;

/// The edges [`resolved_edges`] kept.
#[derive(Debug, Default)]
pub(crate) struct ResolvedEdges {
    /// `replaced drawer id -> replacement drawer id`.
    pub(crate) edges: HashMap<Uuid, Uuid>,
    /// #14232: an edge was dropped because its replacement could not be read,
    /// so its drawer may be a replaced one.
    pub(crate) unread: bool,
}

/// The `superseded_by` edges of `ids` whose replacement is a drawer of the
/// palace.
///
/// Why (#9462, ADR-0028 D5/C9): an edge is honoured only when it resolves to a
/// real drawer. Live palaces carry edges to drawers that were never written;
/// honouring one halves the only surviving copy with nothing to replace it.
/// What: the KG read, then [`keep_resolved`]. A replacement in the in-memory
/// drawer table resolves without I/O; any other is point-read from the redb
/// drawer row on the blocking pool, since the table can miss a row redb holds.
/// The caller bounds the wait.
/// Test: `an_edge_to_a_missing_drawer_demotes_nothing`,
/// `an_edge_to_an_existing_drawer_is_still_honoured`,
/// `an_unverifiable_replacement_demotes_nothing`.
pub(crate) async fn resolved_edges(
    handle: &PalaceHandle,
    ids: Vec<Uuid>,
) -> anyhow::Result<ResolvedEdges> {
    let edges = handle.kg.superseded_by_many(ids).await?;
    if edges.is_empty() {
        return Ok(ResolvedEdges::default());
    }
    let in_table: HashSet<Uuid> = {
        let targets: HashSet<Uuid> = edges.values().copied().collect();
        let drawers = handle.drawers.read();
        drawers
            .iter()
            .filter(|d| targets.contains(&d.id))
            .map(|d| d.id)
            .collect()
    };
    let on_disk: Vec<Uuid> = edges
        .values()
        .filter(|r| !in_table.contains(r))
        .copied()
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let mut found: HashMap<Uuid, anyhow::Result<bool>> =
        in_table.into_iter().map(|id| (id, Ok(true))).collect();
    if !on_disk.is_empty() {
        let kg = Arc::clone(&handle.kg);
        let read = tokio::task::spawn_blocking(move || {
            on_disk
                .into_iter()
                .map(|id| (id, kg.load_drawer(id).map(|row| row.is_some())))
                .collect::<Vec<_>>()
        })
        .await
        .map_err(|e| anyhow::anyhow!("drawer existence read join error: {e}"))?;
        found.extend(read);
    }
    let unread = found.values().any(Result::is_err);
    let edges = keep_resolved(handle.id.as_str(), edges, |id| match found.get(&id) {
        Some(Ok(exists)) => Ok(*exists),
        Some(Err(e)) => Err(anyhow::anyhow!("{e:#}")),
        None => Ok(false),
    });
    Ok(ResolvedEdges { edges, unread })
}

/// Keep the edges whose replacement `exists` confirms.
///
/// Why (#9462): an edge to no drawer, or to a drawer whose existence cannot be
/// read, does not resolve to a real drawer, so it is not honoured — the same
/// fail-open answer as #9421 and #1713: the recall answers, undemoted.
/// What: `Ok(true)` keeps the edge; `Ok(false)` drops it at DEBUG (the dangling
/// edges are expected in live data); `Err` drops it with a WARN naming the
/// palace and both drawers.
/// Test: `an_edge_to_a_missing_drawer_demotes_nothing`,
/// `an_unverifiable_replacement_demotes_nothing`.
fn keep_resolved<F>(palace: &str, edges: HashMap<Uuid, Uuid>, exists: F) -> HashMap<Uuid, Uuid>
where
    F: Fn(Uuid) -> anyhow::Result<bool>,
{
    edges
        .into_iter()
        .filter(|(old, new)| match exists(*new) {
            Ok(true) => true,
            Ok(false) => {
                // #9462: a dangling edge is not a supersession.
                tracing::debug!(palace, %old, %new, "#9462: superseded_by names no drawer; ignored");
                false
            }
            Err(e) => {
                // #9462: unverifiable, so fail open — no demotion.
                tracing::warn!(
                    palace,
                    %old,
                    %new,
                    "#9462: cannot read whether replacement {new} exists ({e:#}); \
                     {old} is not demoted"
                );
                false
            }
        })
        .collect()
}
