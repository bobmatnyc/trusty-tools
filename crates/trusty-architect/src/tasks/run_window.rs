//! The pure factory-run readers of `factory_tasks.py`: [`epoch`],
//! [`run_state`] and [`window_pct`].
//!
//! Why: the Tasks view draws a factory column's bar from `window_pct`, and
//! the shadow guard forbids live code from naming the `factory` module of
//! `tasks::track`, which holds the store writers. These readers compute from
//! a JSON value and the clock only, so they live outside `tasks::track`,
//! where the guard scans them like any other live code (#12299). This file
//! must not name that module either.
//! What: the `factory` module re-exports all three; its callers are unchanged.
//! Test: `window_pct_matches_python` (tests/views_parity.rs),
//! `factory_check_matches_python` (tests/tasks_w3d2_factory.rs).

use crate::il::json::Json;
use crate::pystrptime::strptime;

/// `epoch(s)`: `%Y-%m-%dT%H:%M:%SZ`, else with `.%f`; `None` otherwise.
pub fn epoch(s: Option<&Json>) -> Option<f64> {
    let s = s?.as_str()?;
    strptime(s, "%Y-%m-%dT%H:%M:%SZ")
        .or_else(|| strptime(s, "%Y-%m-%dT%H:%M:%S.%fZ"))
        .map(|(us, _)| us as f64 / 1e6)
}

/// `run_state(f, now)`: `waiting`, `overdue` or `moving`.
pub fn run_state(f: &Json, now: f64) -> &'static str {
    if !f.get("last_run_at").is_some_and(Json::truthy) {
        return "waiting";
    }
    match epoch(f.get("next_due")) {
        Some(due) if now > due => "overdue",
        _ => "moving",
    }
}

/// Why: `window_pct(f, now)`, the Tasks view's bar for a factory task's
/// current cadence window (#12299).
/// What: 100 while [`run_state`] is `moving`, else 0.
/// Test: `window_pct_matches_python` (tests/views_parity.rs).
pub fn window_pct(f: &Json, now: f64) -> i64 {
    if run_state(f, now) == "moving" {
        100
    } else {
        0
    }
}
