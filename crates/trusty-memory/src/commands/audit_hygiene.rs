//! `trusty-memory audit hygiene` — stale and duplicate drawer counts per
//! palace, for the fortnightly memory checkup (#12742).
//!
//! Why: the checkup measured recall quality and latency but nothing about what
//! a palace holds that recall should no longer serve, so a palace filling with
//! outdated or repeated drawers went unseen until recall degraded.
//! What: reads each palace's drawer table and its `superseded_by` edges from a
//! private copy of `kg.redb` ([`with_store_copy`], never the live file, so it
//! is safe beside a running daemon and writes nothing to any palace) and
//! reports counts and rates only — no drawer text or id. The definitions use
//! only what the store already records:
//!
//! - **stale**: a drawer that is expired or superseded. *Expired*: its
//!   `expires_at` is strictly before the scan time (`Drawer::is_expired_at`,
//!   recall's test); the daemon purges such rows only when it next opens the
//!   palace, so until then they sit on disk. *Superseded*: it carries a
//!   `superseded-by:<uuid>` retirement tag (`Drawer::retired_by`), or it has
//!   an active `superseded_by` edge to another drawer of the same palace —
//!   the two records default recall uses to leave it out
//!   (`tools::recall_supersede_view`, ADR-0074). A drawer matching more than
//!   one rule counts once.
//! - **duplicate**: a drawer whose `content_hash` (the normalized-content
//!   digest, `engine::content_hash`) equals that of another drawer in the same
//!   palace. The count is the extra copies: drawers minus distinct hashes, so
//!   a group of three identical drawers adds two.
//!
//! Rates divide by the palace's readable drawers; an empty palace has none.
//! Test: `hygiene_counts_expired_superseded_and_duplicate_drawers`,
//! `an_empty_palace_has_no_rates`,
//! `scan_counts_a_real_palace_from_a_copy_and_leaves_it_unchanged`,
//! `json_output_is_counts_only`.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::Path;

use crate::engine::PalaceRegistry;
use crate::engine::palace::Drawer;
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::Serialize;
use uuid::Uuid;

use super::audit_secrets::StoreState;
use super::store_snapshot::{SCRATCH_PREFIX, STALE_COPY_AGE, sweep_stale_copies, with_store_copy};

/// One palace's stale and duplicate counts. Carries no drawer text or id.
///
/// What: `stale = |expired ∪ superseded|`; `duplicate` counts extra copies
/// (drawers minus distinct content hashes) across `duplicate_groups` hashes
/// held by more than one drawer. `unreadable` counts drawer rows that could
/// not be decoded and so are in no other count. Rates are `None` when
/// `drawers` is 0.
/// Test: `hygiene_counts_expired_superseded_and_duplicate_drawers`.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct PalaceHygiene {
    pub palace: String,
    pub store: StoreState,
    pub drawers: usize,
    pub unreadable: usize,
    pub stale: usize,
    pub expired: usize,
    pub superseded: usize,
    pub duplicate: usize,
    pub duplicate_groups: usize,
    pub stale_rate: Option<f64>,
    pub duplicate_rate: Option<f64>,
    pub error: Option<String>,
}

/// Count stale and duplicate drawers in one palace's drawer set.
///
/// Why: the pure core, so the definitions in the module doc are tested
/// without a store.
/// What: a drawer is superseded when it carries a retirement tag or when
/// `edges` (drawer id to its `superseded_by` replacement) holds an edge whose
/// replacement is another drawer in `drawers` (as recall's `resolved_edges`
/// requires). `now` is the scan time expiry is judged at.
/// Test: `hygiene_counts_expired_superseded_and_duplicate_drawers`,
/// `an_empty_palace_has_no_rates`.
pub fn palace_hygiene(
    palace: &str,
    drawers: &[Drawer],
    edges: &HashMap<Uuid, Uuid>,
    now: DateTime<Utc>,
) -> PalaceHygiene {
    let ids: HashSet<Uuid> = drawers.iter().map(|d| d.id).collect();
    let mut out = PalaceHygiene {
        palace: palace.to_string(),
        drawers: drawers.len(),
        ..Default::default()
    };
    let mut by_hash: HashMap<_, usize> = HashMap::new();
    for d in drawers {
        // #12742 review: recall's own expiry test (strict) and both of its
        // retirement records — the `superseded-by:` tag or a resolved edge.
        let expired = d.is_expired_at(now);
        let superseded = d.retired_by().is_some()
            || edges
                .get(&d.id)
                .is_some_and(|r| *r != d.id && ids.contains(r));
        out.expired += usize::from(expired);
        out.superseded += usize::from(superseded);
        out.stale += usize::from(expired || superseded);
        *by_hash.entry(d.content_hash()).or_default() += 1;
    }
    out.duplicate = drawers.len() - by_hash.len();
    out.duplicate_groups = by_hash.values().filter(|n| **n > 1).count();
    let rate = |n: usize| (out.drawers > 0).then(|| n as f64 / out.drawers as f64);
    out.stale_rate = rate(out.stale);
    out.duplicate_rate = rate(out.duplicate);
    out
}

/// Scan every palace (or one) under `registry_dir` from store copies.
///
/// What: lists palaces from disk; for each, reads drawers and their
/// `superseded_by` edges from a copy made under `scratch_parent`. A palace
/// with no store is `Absent`; one that cannot be read is an error row and the
/// scan continues. A `palace_filter` naming no palace is an error.
/// Test: `scan_counts_a_real_palace_from_a_copy_and_leaves_it_unchanged`.
pub fn scan_palaces(
    registry_dir: &Path,
    palace_filter: Option<&str>,
    scratch_parent: &Path,
    now: DateTime<Utc>,
) -> Result<Vec<PalaceHygiene>> {
    let palaces = PalaceRegistry::list_palaces(registry_dir)?;
    let mut out = Vec::new();
    for palace in palaces {
        let id = palace.id.0.clone();
        if palace_filter.is_some_and(|f| f != id) {
            continue;
        }
        let read = with_store_copy(&palace.data_dir, scratch_parent, |store| {
            let (drawers, unreadable) =
                store.load_drawers_with_skipped().context("load drawers")?;
            let ids: Vec<Uuid> = drawers.iter().map(|d| d.id).collect();
            let edges = store
                .superseded_by_many(&ids)
                .context("read superseded_by edges")?;
            let mut row = palace_hygiene(&id, &drawers, &edges, now);
            row.unreadable = unreadable;
            Ok(row)
        });
        out.push(match read {
            Ok(Some(row)) => row,
            Ok(None) => PalaceHygiene {
                palace: id,
                store: StoreState::Absent,
                ..Default::default()
            },
            // #12742: outermost message only, as `audit secrets` does — the
            // chain below it comes from the store and could quote stored bytes.
            Err(e) => PalaceHygiene {
                palace: id,
                store: StoreState::Error,
                error: Some(e.to_string()),
                ..Default::default()
            },
        });
    }
    if let Some(name) = palace_filter
        && out.is_empty()
    {
        anyhow::bail!("no palace named `{name}` under {}", registry_dir.display());
    }
    Ok(out)
}

/// Sum the rows into one estate-wide row named `total`.
fn total(rows: &[PalaceHygiene]) -> PalaceHygiene {
    let mut t = PalaceHygiene {
        palace: "total".to_string(),
        ..Default::default()
    };
    for r in rows {
        t.drawers += r.drawers;
        t.unreadable += r.unreadable;
        t.stale += r.stale;
        t.expired += r.expired;
        t.superseded += r.superseded;
        t.duplicate += r.duplicate;
        t.duplicate_groups += r.duplicate_groups;
    }
    let rate = |n: usize| (t.drawers > 0).then(|| n as f64 / t.drawers as f64);
    t.stale_rate = rate(t.stale);
    t.duplicate_rate = rate(t.duplicate);
    t
}

/// Format an optional rate as a fixed four-place number, or `-`.
fn fmt_rate(r: Option<f64>) -> String {
    r.map_or_else(|| "-".to_string(), |v| format!("{v:.4}"))
}

/// Render the rows as text, one line per palace plus a total, or as JSON
/// `{ "palaces": [...], "totals": {...} }`. Counts and palace ids only.
///
/// Test: `json_output_is_counts_only`.
pub fn render(out: &mut dyn Write, rows: &[PalaceHygiene], json: bool) -> Result<()> {
    let t = total(rows);
    if json {
        let doc = serde_json::json!({ "palaces": rows, "totals": t });
        writeln!(out, "{}", serde_json::to_string_pretty(&doc)?)?;
        return Ok(());
    }
    for r in rows.iter().chain(std::iter::once(&t)) {
        if let Some(e) = &r.error {
            writeln!(out, "palace={} store=error error={e}", r.palace)?;
            continue;
        }
        writeln!(
            out,
            "palace={} drawers={} unreadable={} stale={} expired={} superseded={} \
             duplicate={} duplicate_groups={} stale_rate={} duplicate_rate={}",
            r.palace,
            r.drawers,
            r.unreadable,
            r.stale,
            r.expired,
            r.superseded,
            r.duplicate,
            r.duplicate_groups,
            fmt_rate(r.stale_rate),
            fmt_rate(r.duplicate_rate),
        )?;
    }
    Ok(())
}

/// CLI entry point for `trusty-memory audit hygiene`.
///
/// What: resolves the data root, sweeps store copies a dead run left, scans
/// on a blocking thread with copies under a private run dir, renders, and
/// fails when any palace errored or had unreadable rows, so a partial scan
/// never reads as complete.
/// Test: not unit-tested (process-level entry point); [`scan_palaces`] and
/// [`render`] are the tested surfaces.
pub async fn handle_audit_hygiene(palace: Option<String>, json: bool) -> Result<()> {
    let data_dir = trusty_common::resolve_data_dir("trusty-memory")
        .context("resolve trusty-memory data dir")?;
    let registry_dir = crate::resolve_palace_registry_dir(data_dir);
    let tmp = std::env::temp_dir();
    sweep_stale_copies(&tmp, STALE_COPY_AGE);
    let run_dir = tempfile::TempDir::with_prefix_in(SCRATCH_PREFIX, &tmp)
        .context("create scratch dir for the audit run")?;
    let run_path = run_dir.path().to_path_buf();
    let rows = tokio::task::spawn_blocking(move || {
        scan_palaces(&registry_dir, palace.as_deref(), &run_path, Utc::now())
    })
    .await
    .context("audit hygiene scan task")??;
    render(&mut std::io::stdout().lock(), &rows, json)?;
    let t = total(&rows);
    let errors = rows.iter().filter(|r| r.error.is_some()).count();
    if errors > 0 || t.unreadable > 0 {
        anyhow::bail!(
            "audit hygiene: incomplete scan — {errors} palace(s) could not be read; \
             {} unreadable drawer row(s) were not counted",
            t.unreadable
        );
    }
    Ok(())
}

#[cfg(test)]
#[path = "audit_hygiene_tests.rs"]
mod tests;
