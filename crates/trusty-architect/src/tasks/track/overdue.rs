//! #12301 wire-3c: the factory overdue check, compute only, for the poller's shadow tap.
//!
//! Why: until the poller flip (#12293) the live factory step is Python's. A
//! shadow cycle needs the Rust answer to compare with it, through a path
//! that cannot write; the live Rust step is `poller::steps::ledger_factory_live`.
//! What: [`compute`] runs the factory check with `write` false (it plans
//! no store update), builds the one batched `factory_overdue` alert as the
//! wrapper does (display `[dashboard]: factory overdue: <detail>`), and the
//! cue the live path would type into each overdue session, naming
//! `<inbox>/factory-actions/<session>.md` (none where the live path refuses
//! the cue, as for a session whose name is not a plain file name). It writes
//! no file, sends nothing and reads only the inbox's `pm-messages.jsonl`.
//! Test: `factory_tap_in_shadow_writes_no_store_and_types_nothing`
//! (tests/ledger_wire3c_cycle.rs), `shadow_writers_are_unreachable_from_entry_points`.

use std::path::Path;

pub use super::factory::FactoryRig;
pub use super::steer::Item;

use super::factory;
use super::factory_send::{actions_path, cue_text, item_actions, overdue_alert_parts};
use crate::classify::{Alert, alert};
use crate::il::json::Json;

/// What [`compute`] found.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OverdueOut {
    /// The `factory_overdue` alert; empty when nothing is overdue.
    pub alerts: Vec<Alert>,
    /// `(session, cue)` per overdue session, in the check's row order.
    pub would_send: Vec<(String, String)>,
    /// The check's overdue rows, `(item id, session, next_due)`, sorted.
    pub overdue: Vec<(String, String, String)>,
}

/// The one batched `factory_overdue` alert of the check's `rows`, as the
/// wrapper builds it; `None` when nothing is overdue.
// #12301 wire-3f: shared with the live step.
pub fn overdue_alert(rows: &[(String, String, String)], now: f64) -> Option<Alert> {
    let (fp, detail) = overdue_alert_parts(rows)?;
    let mut a = alert("factory_overdue", &fp, &detail, "", "", now);
    a.display = format!("[dashboard]: factory overdue: {detail}");
    Some(a)
}

/// Why: the shadow tap's whole factory step, with no writer in reach.
/// What: see the module docs; `items` and `sessions` are the store's
/// collections, `inbox` the poller's inbox.
/// Test: `factory_tap_in_shadow_writes_no_store_and_types_nothing`.
///
/// # Errors
/// The check's errors: a factory item without `session` or `cadence`, or an
/// unreadable `pm-messages.jsonl` line.
pub fn compute(
    now: f64,
    items: &[Item],
    sessions: &[Item],
    inbox: &Path,
    rig: &FactoryRig,
) -> Result<OverdueOut, String> {
    let found = factory::check(now, items, sessions, inbox, rig, false)?;
    let mut out = OverdueOut {
        alerts: overdue_alert(&found.overdue, now).into_iter().collect(),
        ..OverdueOut::default()
    };
    let dir = inbox.join("factory-actions");
    for (id, session, _) in &found.overdue {
        let f = items
            .iter()
            .find(|d| d.id == *id)
            .and_then(|d| d.data.get("factory"))
            .unwrap_or(&Json::Null);
        // #12301: no cue where the live path refuses one.
        let cue = actions_path(&dir, session)
            .and_then(|path| cue_text(&path, item_actions(f)?.len(), now, rig));
        if let Ok(cue) = cue {
            out.would_send.push((session.clone(), cue));
        }
    }
    out.overdue = found.overdue;
    Ok(out)
}
