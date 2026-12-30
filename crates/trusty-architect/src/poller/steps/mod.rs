//! Poller steps ported from the prototype's features that no #9171 phase
//! owns, one module per feature (#9801).
//!
//! Why: `fleet-poll.py` cannot be removed until each of its by-path modules
//! is ported or ruled out; keeping each step in its own module keeps
//! `cycle.rs` to one call per step.
//! What: slice 1 ports [`usage`] (sampling and `usage` alerts, run by the
//! cycle) and [`notify_macos`] (the notification for `architect_*` alerts,
//! run after the alerts are written). df-T7i P1b adds [`scripts`]; #11540
//! adds [`ledger_shim`]; #12301 runs its ten steps in Rust ([`ledger_cycle`]).
//! Test: see each module.

// #12301 wire-3: the cycle's ledger step, all ten steps in Rust.
pub mod ledger_cycle;
// #12301 wire-3c: morning_brief and dream, in Rust.
pub mod ledger_daily;
// #12301 wire-3b: run_dashboard_updates and stale_tasks, in Rust.
pub mod ledger_dash;
// #12301 wire-3c: list_panes and exited_step, in Rust.
pub mod ledger_exited;
// #12301 wire-3c: factory_overdue as the shadow-only, compute-only tap.
pub mod ledger_factory;
// #12301 wire-3f: factory_overdue live, the one step that types a cue.
pub mod ledger_factory_live;
// #12301 wire-3d: a shadow cycle's live reads for the per-step parity.
pub mod ledger_probe;
// #12301 wire-3c: the per-step and tap lines a shadow cycle logs.
pub mod ledger_trace;
// #12301 wire-3: the Rust FleetPoll for the ledger steps already ported.
pub mod ledger_fleet;
// #12301: the port of fleet-poll-ledger.py; wire-3 runs it from `ledger_cycle`.
pub mod ledger_run;
// #11540: the ledger step's cadence, state keys and result.
pub mod ledger_shim;
// MB1595 window 3: reminders the live poller fired, in a shadow run.
pub mod live_reminders;
pub mod notify_macos;
// #12301: the scripts' cadence clocks, shared by `--once` processes.
mod script_clocks;
// #13847: how each timed script's runs ended, and its stderr.
mod script_exits;
// df-T7i P1b: the prototype's run_* scripts, started on its cadence.
pub mod scripts;
// #13850: the Rust runtime self-test the script steps start, and its canary root.
pub mod selftest_step;
pub mod usage;
