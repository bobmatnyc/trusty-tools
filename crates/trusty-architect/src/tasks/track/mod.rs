//! Task tracking (SPEC-TRACK-01), part 1 of the tasks slice: the Rust port
//! of the pure rules and readers of `task_budget.py`, `task_events.py`,
//! `task_movement.py`, `task_progress.py`, `task_tokens.py`,
//! `track_events.py` and `track_gh.py` (#12292, W3d1 of epic #12025).
//!
//! Why: the dashboard Tasks view and the poller's tracking jobs move to Rust
//! once each script's output replays with zero diffs on synthetic fixtures.
//! What: [`budget`], [`events`], [`movement`], [`progress`], [`tokens`],
//! [`track_events`] and [`track_gh`], over the shared id grammar [`tag`] and
//! time readers [`iso`]. Part 2 adds the incremental readers
//! ([`event_store`], [`token_ledger`], [`annotate`] with [`item_fields`] and
//! [`spend`]), the progress sources [`git_tx`], the `gh` runner [`gh_run`],
//! and the `task_ingest.py` resolution ([`resolve`] over [`dash_ctx`]).
//! Writers: [`budget::append_log`] (the budget audit log) and the trial
//! store [`shadow`]; every live-store writer (`tasks.db`, the token state)
//! writes only under a [`shadow::ShadowRoot`] until the poller flip.
//! The remaining W3d1 parts: [`progress_run`] (the progress pulse and its
//! state), the `task_ingest.py` writer ([`ingest`] over [`ingest_scan`] and
//! [`ingest_db`]), and the script entry points ([`cli`], with `cli_ingest`).
//! Test: `tests/tasks_track_parity.rs`, `tests/tasks_track_part2.rs`,
//! `tests/tasks_track_ingest.rs`, `tests/tasks_track_cli.rs`.

pub mod annotate;
pub mod budget;
pub mod cli; // #12292: the script entry points
mod cli_ingest;
pub mod dash_ctx;
pub mod event_store;
pub mod events;
pub mod gh_run;
pub mod git_tx;
pub mod ingest;
pub mod ingest_db;
pub mod ingest_scan;
pub mod iso;
pub mod item_fields;
mod ledger_files; // the file side of `token_ledger`
pub mod movement;
pub mod progress;
pub mod progress_run;
pub mod resolve;
pub mod shadow;
pub mod spend;
pub mod tag;
pub mod token_ledger;
pub mod tokens;
pub mod track_events;
pub mod track_gh;
