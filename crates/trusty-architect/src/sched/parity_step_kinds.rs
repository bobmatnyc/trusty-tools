//! #12301 wire-3d: which ledger step raises which alert kind.
//!
//! Why: live `alerts.jsonl` rows carry no step, so the per-step alert
//! parity attributes a row to a ledger step by its kind alone. That is
//! only sound for a kind exactly one step raises.
//! What: [`STEP_KINDS`] is read off the Rust step code: each entry names
//! the step, the kind its `alert` call passes as a literal, and the file
//! that call is in. `run_dashboard_updates` returns no alert
//! (`ledger_run::call`), so it has no entry. `factory_overdue` has none
//! either: in a shadow cycle its alerts are the Python remainder's, not
//! attributed; the tap parity (C) covers it. [`UNATTRIBUTED`] lists the
//! kinds another code path also raises; [`attribute`] keeps them out of
//! every step.
//! Test: `step_kind_table_has_no_kind_in_two_steps`,
//! `step_kind_table_matches_the_alert_calls_in_src`,
//! `shared_kinds_are_unattributed`.

/// `(step, kind, file of its alert call)`, in `ledger_run::STEPS` order.
pub const STEP_KINDS: [(&str, &str, &str); 8] = [
    // `RustFleetPoll::il_cron`.
    ("il_cron", "il_cron", "src/poller/steps/ledger_fleet.rs"),
    // `RustFleetPoll::share_request`.
    (
        "share_request",
        "share_request",
        "src/poller/steps/ledger_fleet.rs",
    ),
    // `reminder_alert`.
    ("reminder", "reminder", "src/poller/steps/ledger_fleet.rs"),
    // `RustFleetPoll::ctx_watch`.
    ("ctx_watch", "ctxwatch", "src/poller/steps/ledger_fleet.rs"),
    // `ledger_dash` stale alert.
    (
        "stale_tasks",
        "stale_tasks",
        "src/poller/steps/ledger_dash.rs",
    ),
    // #12301: no `factory_overdue`: in a shadow cycle its alerts come from
    // the Python remainder, so A would compare Python with Python; C
    // compares the tap instead.
    // `ledger_daily` morning alert.
    (
        "morning_brief",
        "morning_brief",
        "src/poller/steps/ledger_daily.rs",
    ),
    // `ledger_daily` dream alert.
    ("dream", "dream", "src/poller/steps/ledger_daily.rs"),
    // `ledger_exited` exit alert.
    (
        "exited_step",
        "session_exited",
        "src/poller/steps/ledger_exited.rs",
    ),
];

/// `(kind, other emitter)`: kinds kept out of per-step attribution.
pub const UNATTRIBUTED: [(&str, &str); 3] = [
    // A shadow cycle also raises it for reminders the live poller fired.
    (
        "reminder",
        "src/poller/steps/live_reminders.rs shadow_reminder_step",
    ),
    // One per failed step, whichever step failed (`ledger_cycle::collect`).
    ("ledger_shim", "every ledger step's failure"),
    // #11826: the headline excludes it (shared debounce state); the step
    // gate must not judge it either.
    (
        "ctxwatch",
        "src/poller/steps/ledger_fleet.rs in the live poller too: shared debounce state, the first poller to run raises it",
    ),
];

/// Where a kind's rows go in the per-step parity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Attribution {
    /// The one step that raises it.
    Step(&'static str),
    /// A ledger kind another path also raises.
    Unattributed,
    /// Not a ledger kind.
    Other,
}

/// The [`Attribution`] of `kind`.
pub fn attribute(kind: &str) -> Attribution {
    if UNATTRIBUTED.iter().any(|(k, _)| *k == kind) {
        return Attribution::Unattributed;
    }
    STEP_KINDS
        .iter()
        .find(|(_, k, _)| *k == kind)
        .map_or(Attribution::Other, |(s, _, _)| Attribution::Step(s))
}
