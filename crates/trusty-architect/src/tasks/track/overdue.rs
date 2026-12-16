//! #12301 wire-3c: the factory overdue check, compute only, for the poller's shadow tap.
//!
//! Why: `fleet-poll.factory_overdue_alerts` stays live in Python until the
//! poller flip (#12293), so its store update and its cue stay there. A
//! shadow cycle still needs the Rust answer to compare with it, through a
//! path that cannot write.
//! What: [`compute`] runs the factory check with `write` false (it plans
//! no store update), builds the one batched `factory_overdue` alert as the
//! wrapper does (display `[dashboard]: factory overdue: <detail>`), and the
//! cue the live path would type into each overdue session, naming
//! `<inbox>/factory-actions/<session>.md` (a session whose name is not a
//! plain file name gets no cue, as the live path refuses it). It writes no
//! file, sends nothing and reads only the inbox's `pm-messages.jsonl`.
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
    let mut out = OverdueOut::default();
    if let Some((fp, detail)) = overdue_alert_parts(&found.overdue) {
        let mut a = alert("factory_overdue", &fp, &detail, "", "", now);
        a.display = format!("[dashboard]: factory overdue: {detail}");
        out.alerts.push(a);
    }
    let dir = inbox.join("factory-actions");
    for (id, session, _) in &found.overdue {
        let Ok(path) = actions_path(&dir, session) else {
            continue;
        };
        let f = items
            .iter()
            .find(|d| d.id == *id)
            .and_then(|d| d.data.get("factory"))
            .unwrap_or(&Json::Null);
        let cue = cue_text(&path, item_actions(f).len(), now, rig);
        out.would_send.push((session.clone(), cue));
    }
    out.overdue = found.overdue;
    Ok(out)
}
