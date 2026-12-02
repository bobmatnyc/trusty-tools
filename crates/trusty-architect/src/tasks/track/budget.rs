//! `task_budget.py`: a token budget per task, percent = spent / budget,
//! re-budgeted at the 25/50/75/100 % checkpoints from observed progress.
//!
//! Why: the dashboard estimates task completion from tokens, and the figure
//! must be deterministic: no clock, no random source, every ordering by
//! (time, key).
//! What: [`seed_budget`] (median of closed tasks, else [`DEFAULT_SEED`]),
//! [`observed`] (evidence rank), [`replay`] (hour-by-hour checkpoint
//! re-budgeting), [`percent`], and [`append_log`] (the idempotent
//! `task-budget-log.jsonl` audit trail under the trial [`ShadowRoot`]; not
//! dashboard state).
//! Test: `tests/tasks_track_parity.rs` (`budget_matches_python`,
//! `append_log_matches_python_bytes`).
// #12292: W3d1 tasks part 1.

use std::io::Write as _;

use super::shadow::ShadowRoot;

use crate::poller::pyfmt::py_float_repr;
use crate::pyval::json_str;

/// The checkpoints, percent of the current budget.
pub const CHECKPOINTS: [u32; 4] = [25, 50, 75, 100];
/// Tasks of history needed before a median seeds the budget.
pub const MIN_HISTORY: usize = 3;
/// Seeds round to this many units.
pub const SEED_ROUND: i64 = 1000;
/// The seed with too little history.
pub const DEFAULT_SEED: i64 = 10_000_000;
/// Most an open task's percent shows.
pub const PCT_CAP: i64 = 99;
const FACTOR_BY_DELTA: [(i64, f64); 5] = [(-2, 2.0), (-1, 1.5), (0, 1.0), (1, 0.8), (2, 0.6)];
const STEP_RANK: [(f64, i64); 3] = [(0.75, 4), (0.5, 3), (0.25, 2)];

/// `EXPECTED_RANK[checkpoint]`.
fn expected_rank(c: u32) -> i64 {
    match c {
        25 => 2,
        50 => 3,
        _ => 4,
    }
}

/// `STAGE_RANK.get(stage, 0)`.
fn stage_rank(stage: &str) -> i64 {
    match stage {
        "dispatched" => 1,
        "working" => 2,
        "pr_open" => 3,
        "pr_merged" => 4,
        "live_check" => 5,
        "ledger_closed" | "closed" => 6,
        _ => 0,
    }
}

/// `SIGNAL_TEXT.get(stage, stage)`.
fn signal_text(stage: &str) -> &str {
    match stage {
        "none" => "no tracked work yet",
        "dispatched" => "dispatched, no work reported",
        "working" => "no PR yet",
        "pr_open" => "PR open, not merged",
        "pr_merged" => "merged, live check pending",
        "live_check" => "live check done",
        "ledger_closed" => "ledger closed",
        "closed" => "closed",
        other => other,
    }
}

/// `CEILING_BY_RANK.get(rank, 0.25)`.
fn ceiling(rank: i64) -> f64 {
    match rank {
        2 => 0.6,
        3 => 0.8,
        4 => 0.9,
        5 | 6 => 0.95,
        _ => 0.25,
    }
}

/// `factor_for(delta)`.
pub fn factor_for(delta: i64) -> f64 {
    FACTOR_BY_DELTA
        .iter()
        .find(|(lim, _)| delta <= *lim)
        .map_or(FACTOR_BY_DELTA[4].1, |(_, f)| *f)
}

/// `int(round(x))`: round half to even.
fn py_round(x: f64) -> i64 {
    x.round_ties_even() as i64
}

/// `_round(v)`.
fn round_seed(v: f64) -> i64 {
    (py_round(v / SEED_ROUND as f64) * SEED_ROUND).max(SEED_ROUND)
}

/// `statistics.median` of a non-empty list.
fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    let n = v.len();
    if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

/// One closed task: `(closed_at epoch, goal, final spend)`.
pub type HistoryRow = (f64, Option<String>, f64);

/// `seed_budget(goal, history, start)`: `(budget, label)`.
pub fn seed_budget(
    goal: Option<&str>,
    history: &[HistoryRow],
    start: Option<f64>,
) -> (i64, String) {
    let pool: Vec<&HistoryRow> = history
        .iter()
        .filter(|h| h.2 > 0.0 && start.is_none_or(|s| h.0 < s))
        .collect();
    let same: Vec<f64> = match goal.filter(|g| !g.is_empty()) {
        Some(g) => pool
            .iter()
            .filter(|h| h.1.as_deref() == Some(g))
            .map(|h| h.2)
            .collect(),
        None => Vec::new(),
    };
    if same.len() >= MIN_HISTORY {
        let n = same.len();
        return (
            round_seed(median(same)),
            format!(
                "median of {n} closed tasks of goal {}",
                goal.unwrap_or_default()
            ),
        );
    }
    if pool.len() >= MIN_HISTORY {
        let n = pool.len();
        return (
            round_seed(median(pool.iter().map(|h| h.2).collect())),
            format!("median of {n} closed tasks"),
        );
    }
    (DEFAULT_SEED, "default".to_owned())
}

/// `observed(stage, steps_frac, closed)`: `(rank, signal text)`.
pub fn observed(stage: &str, steps_frac: Option<f64>, closed: bool) -> (i64, String) {
    if closed {
        return (6, "closed".to_owned());
    }
    let (mut rank, mut text) = (stage_rank(stage), signal_text(stage).to_owned());
    if let Some(f) = steps_frac
        && let Some((_, r)) = STEP_RANK.iter().find(|(lim, r)| f >= *lim && *r > rank)
    {
        rank = *r;
        text = format!("{}% of steps done", py_round(f * 100.0));
    }
    (rank, text)
}

/// One checkpoint adjustment.
#[derive(Debug, Clone, PartialEq)]
pub struct Adjustment {
    /// The task id.
    pub task: String,
    /// End of the hour it fired in (`hour + 3599`).
    pub at: i64,
    /// The checkpoint crossed.
    pub checkpoint: u32,
    /// Budget before.
    pub old: i64,
    /// Budget after.
    pub new: i64,
    /// `round(new / old, 2)`.
    pub factor: f64,
    /// The evidence text.
    pub signal: String,
    /// Units spent then (truncated).
    pub spent: i64,
}

impl Adjustment {
    /// `json.dumps(row, sort_keys=True)`.
    pub fn to_json(&self) -> String {
        let mut sig = String::new();
        json_str(&self.signal, true, &mut sig);
        let mut task = String::new();
        json_str(&self.task, true, &mut task);
        format!(
            "{{\"at\": {}, \"checkpoint\": {}, \"factor\": {}, \"new\": {}, \"old\": {}, \"signal\": {sig}, \"spent\": {}, \"task\": {task}}}",
            self.at,
            self.checkpoint,
            py_float_repr(self.factor),
            self.new,
            self.old,
            self.spent
        )
    }
}

/// `replay(...)`'s result.
#[derive(Debug, Clone, PartialEq)]
pub struct Replay {
    /// Units spent.
    pub spent: f64,
    /// The final budget.
    pub budget: i64,
    /// Every adjustment, in order.
    pub adjustments: Vec<Adjustment>,
}

/// `round(x, 2)`.
fn round2(x: f64) -> f64 {
    format!("{x:.2}").parse().unwrap_or(x)
}

/// `replay(task, series, seed, observe)`: `series` is `[(hour epoch, units)]`
/// ascending; `observe(t)` is `(rank, signal)` from the evidence up to `t`.
pub fn replay(
    task: &str,
    series: &[(i64, f64)],
    seed: i64,
    mut observe: impl FnMut(i64) -> (i64, String),
) -> Replay {
    let (mut budget, mut spent, mut done, mut adj) = (seed, 0.0_f64, 0_u32, Vec::new());
    for (h, u) in series {
        spent += u;
        let t = h + 3599;
        loop {
            let crossed = CHECKPOINTS
                .iter()
                .rev()
                .copied()
                .find(|c| *c > done && spent >= f64::from(*c) * budget as f64 / 100.0);
            let Some(c) = crossed else { break };
            let (rank, text) = observe(t);
            let f = factor_for(rank - expected_rank(c));
            let new = py_round(budget as f64 * f).max((spent / ceiling(rank)).ceil() as i64);
            adj.push(Adjustment {
                task: task.to_owned(),
                at: t,
                checkpoint: c,
                old: budget,
                new,
                factor: if budget != 0 {
                    round2(new as f64 / budget as f64)
                } else {
                    1.0
                },
                signal: text,
                spent: spent as i64,
            });
            budget = new;
            done = CHECKPOINTS
                .iter()
                .copied()
                .filter(|k| spent >= f64::from(*k) * budget as f64 / 100.0)
                .max()
                .unwrap_or(0);
        }
    }
    Replay {
        spent,
        budget,
        adjustments: adj,
    }
}

/// `percent(spent, budget, closed)`.
pub fn percent(spent: f64, budget: i64, closed: bool) -> i64 {
    if closed {
        return 100;
    }
    if budget == 0 {
        return 0;
    }
    PCT_CAP.min((100.0 * spent / budget as f64) as i64)
}

/// The `(task, at, checkpoint)` key of a stored log line, when it has one.
fn stored_key(line: &str) -> Option<(String, f64, f64)> {
    let r: serde_json::Value = serde_json::from_str(line).ok()?;
    Some((
        r.get("task")?.as_str()?.to_owned(),
        r.get("at")?.as_f64()?,
        r.get("checkpoint")?.as_f64()?,
    ))
}

/// `append_log(rows, path)`: append the rows not yet in the trial log
/// ([`ShadowRoot::budget_log`]; key task, at, checkpoint), sorted by (at,
/// task, checkpoint); the number written.
///
/// # Errors
/// The directory create or the append fails.
// #12292: a ShadowRoot, not a bare path, so no caller can reach the live log.
pub fn append_log(rows: &[Adjustment], shadow: &ShadowRoot) -> std::io::Result<usize> {
    let log = shadow.budget_log();
    let path = log.as_path();
    let have: Vec<(String, f64, f64)> = match std::fs::read(path) {
        Ok(bytes) => String::from_utf8_lossy(&bytes)
            .lines()
            .filter_map(stored_key)
            .collect(),
        Err(_) => Vec::new(),
    };
    let mut new: Vec<&Adjustment> = rows
        .iter()
        .filter(|r| {
            !have
                .iter()
                .any(|(t, a, c)| *t == r.task && *a == r.at as f64 && *c == f64::from(r.checkpoint))
        })
        .collect();
    if new.is_empty() {
        return Ok(0);
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    new.sort_by(|a, b| (a.at, &a.task, a.checkpoint).cmp(&(b.at, &b.task, b.checkpoint)));
    let mut text = String::new();
    for r in &new {
        text.push_str(&r.to_json());
        text.push('\n');
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?
        .write_all(text.as_bytes())?;
    Ok(new.len())
}
