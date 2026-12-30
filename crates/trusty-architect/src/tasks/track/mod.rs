//! Task tracking (SPEC-TRACK-01), part 1 of the tasks slice: the Rust port
//! of the pure rules and readers of `task_budget.py`, `task_events.py`,
//! `task_movement.py`, `task_progress.py`, `task_tokens.py`,
//! `track_events.py` and `track_gh.py` (#12292, W3d1 of epic #12025).
//!
//! Why: the dashboard Tasks view and the poller's tracking jobs move to Rust
//! once each script's output replays with zero diffs on synthetic fixtures.
//! What: [`budget`], [`events`], [`movement`], [`tokens`],
//! [`track_events`] and [`track_gh`], over the shared id grammar [`tag`] and
//! time readers [`iso`]. Part 2 adds the incremental readers
//! ([`event_store`], [`token_ledger`], [`annotate`] with [`item_fields`] and
//! [`spend`]), the `gh` runner [`gh_run`],
//! and the `task_ingest.py` resolution ([`resolve`] over [`dash_ctx`]).
//! Writers: [`budget::append_log`] (the budget audit log) and the trial
//! store [`shadow`]; every live-store writer (`tasks.db`, the token state)
//! writes only under a [`shadow::ShadowRoot`] until the poller flip.
//! The remaining W3d1 parts: [`progress_run`] (the progress pulse and its
//! state), the `task_ingest.py` writer ([`ingest`] over [`ingest_scan`] and
//! [`ingest_db`]), and the script entry points ([`cli`], with `cli_ingest`).
//! W3d2 (#12293) adds `work_driver.py` ([`work_driver`]), `goal_reconcile.py`
//! ([`goal_reconcile`]), `task_reconcile.py` ([`reconcile`]), `task_steer.py`
//! ([`steer`]), `factory_tasks.py` ([`factory`], [`factory_send`]), the
//! `task_tag.py` remainder ([`tag_pulse`], [`tag_relay`]) and `task_pulse.py`
//! ([`pulse`], [`pulse_run`]), over [`drive_io`]; their writers take every path
//! from the same [`shadow::ShadowRoot`], and the `factory-tasks`, `task-tag`
//! and `task-pulse` verbs join the script entry points.
//! W3d3 (#12471) adds the structured `il` block ([`tag_block`] over
//! [`mask_shapes`]), the `task_pulse.py` read verbs ([`pulse_views`]) and
//! the `task-steer`, `task-reconcile`, `goal-reconcile` and `work-driver`
//! verbs. The #12294 re-sync replaces the `task_progress.py` step rule with
//! the points rule ([`points`], run by [`progress_run`] over [`progress_inputs`]).
//! Test: `tests/tasks_track_parity.rs`, `tests/tasks_track_part2.rs`,
//! `tests/tasks_track_ingest.rs`, `tests/tasks_track_cli.rs`,
//! `tests/tasks_w3d2.rs` and the `tests/tasks_w3d2_*.rs` files.

pub mod annotate;
pub mod budget;
pub mod cli; // #12292: the script entry points
mod cli_driver; // #12471: W3d3 d, the work-driver verb
mod cli_feeds; // #12299: W4b slice 5, dashboard-feed and board-feed
mod cli_ingest;
mod cli_progress; // #12294: C1b, the task-progress verb
mod cli_pulse; // #12471: W3d3 c, every task_pulse.py verb
mod cli_w3d2; // #12293: the W3d2 verbs
mod cli_w3d3; // #12471: the W3d3 verbs
pub mod dash_ctx;
pub mod drive_io; // #12293: W3d2 shared helpers
pub mod event_store;
pub mod events;
pub mod factory; // #12293: W3d2
pub mod factory_send; // #12293: W3d2
pub mod gh_run;
pub mod goal_reconcile; // #12293: W3d2
pub mod ingest;
pub mod ingest_db;
pub mod ingest_scan;
pub mod iso;
pub mod item_fields;
mod ledger_files; // the file side of `token_ledger`
pub mod mask_shapes; // #12471: W3d3 b
pub mod movement;
pub mod overdue; // #12301 wire-3c: the poller's compute-only factory tap
pub mod pm_event; // #12294: moved out of the sync port; task_progress reads pm_held
pub mod points; // #12294: C1, the task_progress points rule
pub mod progress_inputs; // #12294: C1, the run readers of the points rule
pub mod progress_run;
pub mod pulse; // #12293: W3d2
pub mod pulse_run; // #12293: W3d2
pub mod pulse_views; // #12471: W3d3 c
pub mod reconcile; // #12293: W3d2
pub mod resolve;
pub mod shadow;
pub mod spend;
pub mod steer; // #12293: W3d2
mod sweep_progress; // #12497: stderr progress of a sweep
pub mod tag;
pub mod tag_block; // #12471: W3d3 b
pub mod tag_mode; // #12897: the relay's [pm] task_ref_mode
pub mod tag_pulse; // #12293: W3d2
pub mod tag_relay; // #12293: W3d2
pub mod token_ledger;
mod token_prune; // the file-state bound of `token_ledger`
pub mod token_store; // the ledger state store, import and export
pub mod tokens;
pub mod track_events;
pub mod track_gh;
pub mod unrecorded; // #12301: cues the Python poller left without a record
pub mod work_driver; // #12293: W3d2
