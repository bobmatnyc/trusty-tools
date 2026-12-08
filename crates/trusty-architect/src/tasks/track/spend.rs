//! `task_movement.py`'s token block: a task's spend from the ledger, its
//! budget replay, and the closed-task history that seeds budgets.
//!
//! Why: the dashboard percent is tokens spent over a token budget
//! (#12292); a task whose turns carry no `Task:` stamp falls
//! back to its session's total since creation, labelled `session`.
//! What: [`task_spend`], [`session_spend`], [`TokenContext`],
//! [`closed_history`] and [`tokens_for`] (the `movement.tokens` object).
//! Pure over the ledger; the adjustments go to the caller's sink.
//! Test: `movement_annotate_matches_python` (tests/tasks_track_part2.rs).
// #12292: W3d1 part 2.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::budget::{Adjustment, HistoryRow, observed, percent, replay, seed_budget};
use super::events::Event;
use super::iso::hour_epoch;
use super::item_fields::{ep, iso, py_str_value, steps_fraction};
use super::movement::{aliases, stage_of};
use super::token_ledger::TokenLedger;
use super::tokens::unit;

/// `[(hour epoch, units)]` ascending and the `[in, out, cc5, cc1h, read, turns]` totals.
pub type Spend = (Vec<(i64, f64)>, [i64; 6]);

fn add_row(by_hour: &mut BTreeMap<i64, f64>, tot: &mut [i64; 6], he: i64, row: &[i64]) {
    *by_hour.entry(he).or_insert(0.0) += unit(row);
    for (t, r) in tot.iter_mut().zip(row) {
        *t += r;
    }
}

/// `task_spend(ids, floors, ledger)`: rows of the exact ids after each id's
/// incarnation floor.
pub fn task_spend(
    ids: &[String],
    floors: &BTreeMap<String, Option<i64>>,
    ledger: &TokenLedger,
) -> Spend {
    let (mut by_hour, mut tot) = (BTreeMap::new(), [0_i64; 6]);
    for a in ids {
        let fl = floors.get(a).copied().flatten();
        for (h, _s, row) in ledger.task_rows(a) {
            let Some(he) = hour_epoch(&h) else { continue };
            if fl.is_some_and(|f| he + 3600 <= f) {
                continue;
            }
            add_row(&mut by_hour, &mut tot, he, &row);
        }
    }
    (by_hour.into_iter().collect(), tot)
}

/// `session_spend(session, since, ledger, names)`: every row of one tmux
/// session from `since` on (`names` maps a Claude session id to its tmux name).
pub fn session_spend(
    session: &str,
    since: Option<i64>,
    ledger: &TokenLedger,
    names: &BTreeMap<String, String>,
) -> Spend {
    let (mut by_hour, mut tot) = (BTreeMap::new(), [0_i64; 6]);
    for (k, row) in ledger.rows_ordered() {
        let mut p = k.splitn(3, '|');
        let (Some(h), Some(sid)) = (p.next(), p.next()) else {
            continue;
        };
        let Some(he) = hour_epoch(h) else { continue };
        let name = names.get(sid).map_or(sid, String::as_str);
        if name != session || since.is_some_and(|s| he + 3600 <= s) {
            continue;
        }
        add_row(&mut by_hour, &mut tot, he, row);
    }
    (by_hour.into_iter().collect(), tot)
}

/// What `tokens_for` needs besides the item.
#[derive(Debug)]
pub struct TokenContext<'a> {
    /// The ledger.
    pub ledger: &'a TokenLedger,
    /// `closed_history(docs, ledger)`.
    pub history: Vec<HistoryRow>,
    /// `{tmux session: (total units, unattributed units)}`.
    pub shares: BTreeMap<String, (f64, f64)>,
    /// `{Claude session id: tmux session name}`.
    pub names: BTreeMap<String, String>,
}

impl TokenContext<'_> {
    /// `unattr_pct(session)`: the session's unattributed share, rounded.
    pub fn unattr_pct(&self, session: Option<&str>) -> Option<i64> {
        let (tot, un) = *self.shares.get(session?)?;
        (tot != 0.0).then(|| (100.0 * un / tot).round_ties_even() as i64)
    }
}

/// `closed_history(docs, ledger)`: `(closed_at, goal, spend)` of closed
/// dashboard tasks with spend, sorted by `(closed, str(goal), spend)`.
pub fn closed_history(docs: &[Value], ledger: &TokenLedger) -> Vec<HistoryRow> {
    let mut out: Vec<(f64, Option<String>, f64, String)> = Vec::new();
    for d in docs {
        let x = d.get("data").unwrap_or(&Value::Null);
        let closed = ep(x.get("done_at"));
        let kind_ok = x.get("kind").and_then(Value::as_str) == Some("task");
        let (true, Some("done"), Some(closed)) =
            (kind_ok, x.get("status").and_then(Value::as_str), closed)
        else {
            continue;
        };
        let created = ep(x.get("created"));
        let id = d.get("id").and_then(Value::as_str).unwrap_or_default();
        let mut spent = 0.0;
        for a in aliases(id, x) {
            for (h, _s, row) in ledger.task_rows(&a) {
                let Some(he) = hour_epoch(&h) else { continue };
                if created.is_none_or(|c| he + 3600 > c) && he < closed + 3600 {
                    spent += unit(&row);
                }
            }
        }
        if spent > 0.0 {
            let goal = x.get("goal");
            let key = goal.map_or_else(|| "None".to_owned(), py_str_value);
            out.push((
                closed as f64,
                goal.and_then(Value::as_str).map(str::to_owned),
                spent,
                key,
            ));
        }
    }
    out.sort_by(|a, b| {
        a.0.total_cmp(&b.0)
            .then_with(|| a.3.cmp(&b.3))
            .then_with(|| a.2.total_cmp(&b.2))
    });
    out.into_iter().map(|(c, g, s, _)| (c, g, s)).collect()
}

/// One item's inputs to [`tokens_for`].
#[derive(Debug, Clone, Copy)]
pub struct ItemRef<'a> {
    /// The dashboard item id.
    pub id: &'a str,
    /// Its `data` dict.
    pub data: &'a Value,
    /// Its `step_progress` doc.
    pub steps: Option<&'a Value>,
}

/// `tokens_for(...)`: the `movement.tokens` object; the replay's
/// adjustments are appended to `sink`.
pub fn tokens_for(
    item: ItemRef<'_>,
    work: &[Event],
    floors: &BTreeMap<String, Option<i64>>,
    tctx: &TokenContext<'_>,
    sink: &mut Vec<Adjustment>,
) -> Value {
    let ids = aliases(item.id, item.data);
    let (mut series, mut tot) = task_spend(&ids, floors, tctx.ledger);
    let mut scope = "task";
    let sess = item
        .data
        .get("session")
        .and_then(Value::as_str)
        .map(str::trim);
    if tot[5] == 0
        && let Some(s) = sess.filter(|s| !s.is_empty())
    {
        (series, tot) = session_spend(s, ep(item.data.get("created")), tctx.ledger, &tctx.names);
        scope = if tot[5] != 0 { "session" } else { "task" };
    }
    let start = series.first().map(|(h, _)| *h as f64);
    let goal = item.data.get("goal").and_then(Value::as_str);
    let (seed, label) = seed_budget(goal, &tctx.history, start);
    let observe = |t: i64| {
        let ev: Vec<Event> = work.iter().filter(|e| e.at <= t).cloned().collect();
        observed(
            &stage_of(&ev, false).0,
            steps_fraction(item.data, item.steps, t),
            false,
        )
    };
    let res = replay(item.id, &series, seed, observe);
    sink.extend(res.adjustments.iter().cloned());
    let checkpoint = res.adjustments.last().map_or(Value::Null, |a| {
        json!({"at": a.checkpoint, "old": a.old, "new": a.new, "factor": a.factor,
               "signal": a.signal, "time": iso(a.at as f64)})
    });
    json!({
        "spent": res.spent as i64, "budget": res.budget,
        "pct": percent(res.spent, res.budget, false),
        "in": tot[0], "out": tot[1], "cc": tot[2] + tot[3], "read": tot[4], "turns": tot[5],
        "seed": label, "checkpoint": checkpoint, "scope": scope,
        "adjustments": res.adjustments.len(),
        "unattr_pct": tctx.unattr_pct(item.data.get("session").and_then(Value::as_str)),
        "closed": false,
    })
}
