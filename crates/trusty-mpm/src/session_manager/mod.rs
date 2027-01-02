//! Managed session subsystem.
//!
//! Why: the session manager tracks every agent session the MPM daemon has
//! spawned so that operators can inspect, control, and recover sessions after
//! a daemon restart without losing track of running work.
//! What: re-exports the public types and entry points from `record`, `store`,
//! and `manager` so callers import from one stable path.
//! Test: each sub-module carries its own unit tests; manager integration is
//! tested in `manager::tests`.

pub mod adopt;
pub mod blocked_prompt; // #8393
// #8433 P0: a managed session's end retires its channel taint.
mod channel_taint;
pub mod create;
pub mod decommission;
// #7660: the in-project removal step, `--force` policy and kept reason.
pub mod decommission_force;
// #8663: the content gates on decommission's two `remove_dir_all` routes.
mod decommission_owned;
// #8994 S2c: a decommission's worktree removal, recorded in the ledger.
mod decommission_ledger;
// #13775: the ephemeral reap's decommission, which skips guards with nothing to protect.
mod decommission_reap;
// #9841: answer idempotency — decision ids and the claim.
pub mod decision;
pub mod dedup;
pub mod delete;
pub mod driver;
pub mod hook_sync;
// #10127: the no-live-harness refusal every pane write runs.
mod harness_gate;
// #8663 critic round 1: what tm's provisioning wrote, kept in the git admin dir.
pub(crate) mod provisioning_ledger;
// #4743: the single capability every destructive index DELETE must hold.
mod index_delete_guard;
// #10989: the non-destructive door decommission parks and unloads through.
pub mod index_shutdown;
// #10989: a new session unparks its project's decommission park.
pub mod index_restore;
pub mod injection_status;
// #12224: which directories a live session or tmux pane stands in.
pub mod live_roots;
// #9167 AC5: the inject path's `message` record.
pub mod inject_record;
/// The cross-process JSON-file mechanism `sessions.json` and its siblings share.
pub(crate) mod json_file;
#[cfg(test)]
mod json_file_tests;
pub mod manager;
pub mod naming;
mod numbering;
// #9101: the ownership gate every pane operation runs first.
mod pane_gate;
pub mod pane_identity;
// #9313: re-bind a record to its live pane after a tmux server replacement.
pub mod pane_rebind;
pub mod prune;
// #7619: the stop signal both destructive prune loops read between candidates.
pub mod prune_progress;
// #10988: stop a project's sessions, keep its workspaces and indexes.
pub mod project_decommission;
// #10991: move a session's project directory to the 0700 archive.
pub mod archive_move;
// #10992: remove a session's project directory behind destructive guards.
pub mod project_dir_delete;
pub mod reactivate;
mod reconcile;
pub mod record;
pub mod relaunch;
pub mod rename;
pub mod session_archive;
// #14511: the ended and lost marks on a record's conversation.
pub mod conversation;
// #9238: a record follows its own pane through a `tmux rename-session`.
pub mod rename_follow;
pub mod residency_state;
pub mod restart_ops;
/// #6568: the auto-resume circuit breaker's policy and its persisted counters.
pub mod resume_breaker;
/// #14317: the cross-process lock around every counter-file write.
pub(crate) mod resume_breaker_lock;
/// #8233 item 4: the per-session in-flight resume guard.
pub(crate) mod resume_in_flight;
pub(crate) mod resume_server;
pub(crate) mod resume_workdir;
/// Age-based eviction of terminal records and the slot numbers they hold.
pub mod retention;
/// #9034: the runtime-exit reap's read and re-check, with no guard across tmux.
mod runtime_exit_guard;
/// #8935: whether a live tmux session is a record's own, by its `%N` pane.
pub mod runtime_identity;
mod settle_gone; // #13708
// #13833: `tm __run-finished` records a finished one-shot run.
pub mod run_finished;
// #10101: route a record's tmux calls to the server it lives on.
pub mod launch_server;
/// #14699: registers each spawned session's root and palace for `crate::scope`.
mod scope_bind;
pub mod search_gc;
pub mod session_guard;
pub mod session_kind;
pub mod setters;
pub mod slots;
pub mod snapshot;
pub(crate) mod tmux_route;
// #8942: the lifecycle paths' refusals for the Architect's sessions.
pub mod architect;
pub mod architect_floor;
// #8942: `tm fleet init`'s registration of the Architect's sessions.
pub mod architect_register;
// #14511: which Architect a lost tmux server took, and the one restart attempt.
pub(crate) mod architect_restart;
// #9092: whether a launch spec names the supervisor session (the shim refuses it).
pub mod architect_spawn;
// #6194: `stop` / `stop_with_cause`, split out of `manager.rs` at its SLOC cap.
pub mod stop;
pub mod store;
// #13833: the on-disk form of a record's stop cause.
mod stored_stop_cause;
// #5007: the read-failure fallback's severity split and the `store_health`
// accessor that makes it visible instead of silent.
pub mod store_health;
// #5007: corruption detection and the offline truncate-to-last-valid-document
// repair behind `tm repair session-store`.
pub mod store_integrity;
// #5699: the post-send submit probe — what a pane read can actually establish
// about a `session_send` that tmux accepted.
pub mod submit_probe;
// #12897: the task-id gate on relays, keyed by a mandatory send origin.
pub mod relay_gate;
// #12236: the box text a failed clear left, reported by `session_send`.
pub mod box_residual;
pub mod task_inject;
pub mod workspace_guard;
// #6497: the explicit ownership transfer for a tree whose owner is provably
// dead — the compliant alternative to rebuilding the branch by hand.
pub(crate) mod worktree_adopt;
// #8318: frees an adopted tree's branch and a dead agent's harness lock.
pub(crate) mod worktree_adopt_release;
// #8534 critic round 3: which gitignored agent and skill files tm deployed.
mod worktree_deployed_assets;
// #8534: gitignored run output that `git worktree remove` would delete. `pub`
// for the `tm pr cleanup` probe the binary wires in.
pub mod worktree_ignored_output;
// #4311: the OS-level "is a process standing in here?" gate — the one removal
// check that does not read a registry trusty-mpm or git wrote.
pub(crate) mod worktree_liveness;
// #6927: the operator's standing "never propose these" list, applied as
// `worktree_reclaim::classify`'s first gate.
pub(crate) mod worktree_keep_list;
pub(crate) mod worktree_nested;
// #12339: the reap and the orphan sweep keep a worktree whose branch has an
// open PR, or whose PR state cannot be read.
pub(crate) mod worktree_open_pr_gate;
// #12640: the gate's GitHub budget — one listing per repository, a cache, and
// a stop on a rate-limit refusal.
pub(crate) mod worktree_open_pr_budget;
// #12640: the reclaim survey's one REST pull-request listing per repository,
// stopped at the first refusal.
pub(crate) mod worktree_pr_rest;
// #7771, #8301: the session-safe ownership rule prune and `tm pr cleanup` share.
pub(crate) mod worktree_owner_gate;
pub(crate) mod worktree_ownership;
// #8250: the session a worktree marker names, for `tm issue owner`.
pub mod worktree_maker;
// #8511: the marker's git-admin-dir location, its migration, and the fleet pass.
pub mod worktree_marker_migration;
pub(crate) mod worktree_ownership_location;
// #12224: a live session's cwd keeps the worktree it stands in.
pub(crate) mod worktree_live_cwd;
// #2919: merged-PR reclamation + the disk accounting `tm doctor` reports.
pub(crate) mod worktree_reclaim;
// #6561: the `gh` runner `worktree_reclaim` calls, which reports WHY a lookup
// failed instead of collapsing every failure into an unexplained unknown.
pub(crate) mod worktree_reclaim_gh;
// #6867: decides whether a `gh` poll may be spawned at all — one call in
// flight per query, and no polling of a root that has hung three times running.
pub(crate) mod worktree_reclaim_gh_gate;
// #7267: which merged pull request carried a worktree's work, when the branch
// it is on is not the name that pull request was opened from.
pub(crate) mod worktree_reclaim_pr_match;
// #6507: the verdict vocabulary, including which GATE refused a candidate.
pub(crate) mod worktree_reclaim_verdict;
// #7504: the gate that spares a worktree a live process was launched from — the
// daemon's own working directory or the executable serving the sweep.
pub(crate) mod worktree_reclaim_launch;
// #6806: gate 2's claim resolution — WHICH session claims a candidate, and
// whether that session is the one that invoked the sweep.
pub(crate) mod worktree_reclaim_claim;
// #7652: gate 4 — whether the agent or session a sentinel names has ended.
pub(crate) mod worktree_reclaim_ownership;
// #7771: Claude Code's per-process session registry, the proof that an owner
// session no record names has ended.
pub(crate) mod worktree_claude_registry;
// #7771: which running processes are Claude Code, so an unregistered one
// keeps the registry's proof incomplete.
pub(crate) mod worktree_claude_processes;
// #7232: the ONE place a claim set is built from the store, so the liveness
// probe that keeps a tombstoned record from blocking reclaim cannot be omitted
// by a call site.
pub(crate) mod worktree_claim_source;
// #7652: end-to-end owner-liveness coverage, store → survey → delete loop.
#[cfg(test)]
#[path = "worktree_reclaim_owner_liveness_tests.rs"]
mod worktree_reclaim_owner_liveness_tests;
// #7771: end-to-end coverage for an agent tree whose dispatching Claude session
// a restart or `/clear` replaced.
#[cfg(test)]
#[path = "worktree_reclaim_superseded_owner_tests.rs"]
mod worktree_reclaim_superseded_owner_tests;
// #7771: end-to-end coverage for an owner session no record proves ended.
#[cfg(test)]
#[path = "worktree_reclaim_unrecorded_owner_tests.rs"]
mod worktree_reclaim_unrecorded_owner_tests;
// #13959: end-to-end coverage for a fresh detached tree at `origin/main`'s tip.
#[cfg(test)]
#[path = "worktree_reclaim_detached_age_sweep_tests.rs"]
mod worktree_reclaim_detached_age_sweep_tests;
// #4732: the tri-state "does git still hold state here?" classifier that gates
// every raw directory removal on the worktree teardown path.
mod worktree_protection;
// #2919: the survey and the fresh-recheck delete loop that acts on it.
pub(crate) mod worktree_reclaim_sweep;
// #8994 S3a: the ledger reclaim sweep, through the same gates and remover.
pub(crate) mod worktree_ledger_reclaim;
// #8301: the preview's wall-clock bound and the one batched pull-request listing.
pub(crate) mod worktree_reclaim_budget;
// #7889: gate 5's landed-content admission and its pre-delete re-check.
pub(crate) mod worktree_reclaim_landed;
// #13959: gate 5 keeps a detached tree its git dir shows was recently active.
pub(crate) mod worktree_reclaim_detached_age;
// #8109: a branch with no pull request of its own needs the landed proof, and a
// reclaimed tree's branch is deleted on that proof.
pub(crate) mod worktree_reclaim_branch;
// #7889: the bounded `git fetch` that makes gate 6's landing refs current, so a
// squash-merged branch is not misread as holding unsaved work.
pub(crate) mod worktree_landing_refresh;
// #12500: what a deadline-stopped inventory scan established before it stopped.
pub(crate) mod worktree_inventory_scan;
pub(crate) mod worktree_reconcile;
pub(crate) mod worktree_registry;
// #7885: the one audit line every removal route writes before it deletes.
pub(crate) mod worktree_removal_audit;
// #8782: the path-identity refusal and the partial-delete report every removal shares.
pub(crate) mod worktree_removal_integrity;
// #7196: the machine an SSH config `Host` alias names, so an aliased origin
// resolves to a real GitHub host before it becomes a `--repo` slug.
pub(crate) mod ssh_host_alias;
// #7057: WHICH GitHub repository a directory's pull-request lookups belong to,
// read from that directory's own `origin` rather than inferred by `gh`.
pub(crate) mod worktree_repo_slug;
// #8306: the kill-on-timeout ceiling on every git call the worktree sweeps make.
pub(crate) mod git_ceiling;
pub mod worktree_safety;
// #8782: the project/path bounds of one prune-worktrees pass.
pub mod worktree_scope;
// #8782: the per-path preview rows the prune route returns.
pub(crate) mod worktree_reclaim_preview;

// #7259: `pub(crate)` so the doctor's own tests can drive a manager against
// `FakeTmuxDriver` — the doctor probe's claim set now comes from the store, so
// pinning it needs a controllable tmux answer, and a second fake would be a
// second answer to the same question.
#[cfg(test)]
pub(crate) mod tests;

// #4743: the destructive index-DELETE guard, asserted against a live,
// accepting loopback daemon rather than a dead port.
#[cfg(test)]
mod search_gc_guard_tests;

#[cfg(test)]
mod restart_tests;

#[cfg(test)]
mod reactivate_tests;

#[cfg(test)]
mod backfill_tests;

#[cfg(test)]
mod decommission_tests;

#[cfg(test)]
mod decommission_worktree_tests;

// #8663: the owned-workspace and unclaimed-directory content gates.
#[cfg(test)]
mod decommission_owned_tests;

// #8663 critic round 1: the provisioning ledger, lock and force gates.
#[cfg(test)]
mod decommission_owned_ledger_tests;

// #8540: a FIFO provisioning file never blocks a launch or a decommission.
#[cfg(test)]
mod provisioning_ledger_fifo_tests;

// #11221: a spawn-provisioned workspace passes the dirt and ignored-output checks.
#[cfg(test)]
mod provisioned_dirt_tests;

// #11267: decommission's two delete routes and tm's gitignored settings backups.
#[cfg(test)]
mod decommission_settings_backup_tests;

// #8534 critic round 2: the gitignored-output gate, route by route.
#[cfg(test)]
mod worktree_ignored_output_route_tests;

// #8534 critic round 3: user agents and skills versus tm's deployed ones.
#[cfg(test)]
mod worktree_ignored_output_asset_tests;

// #8511: the marker-location behaviour, through the pre-existing ownership API.
#[cfg(test)]
mod worktree_marker_behaviour_tests;

#[cfg(test)]
mod delete_tests;

#[cfg(test)]
mod rename_tests;

#[cfg(test)]
mod rename_race_tests;

#[cfg(test)]
pub(crate) mod rename_follow_tests; // #11090: `PaneTmux` serves the legacy follow tests

#[cfg(test)]
mod doctor_server_probe_tests;

#[cfg(test)]
mod liveness_tests;

// #13708: an Active record whose tmux session is gone, settled on demand.
#[cfg(test)]
mod tmux_gone_tests;

#[cfg(test)]
mod reap_orphaned_worktrees_tests;

#[cfg(test)]
mod naming_tests;

#[cfg(test)]
mod create_race_tests;

#[cfg(test)]
mod resume_reattach_tests;

#[cfg(test)]
mod server_up_tests;

#[cfg(test)]
mod set_source_id_tests;

#[cfg(test)]
mod refused_spawn_tests;

#[cfg(test)]
mod set_deliverable_id_tests;

#[cfg(test)]
mod dedup_tests;

#[cfg(test)]
mod resume_breaker_tests;

#[cfg(test)]
mod runtime_exit_guard_tests;

#[cfg(test)]
mod runtime_exit_reconcile_tests;

#[cfg(test)]
mod reload_error_tests;

#[cfg(test)]
pub(crate) mod decision_tests;

#[cfg(test)]
mod blocked_prompt_tests;

#[cfg(test)]
mod decision_straddle_tests;

#[cfg(test)]
mod pane_scoped_tests;

#[cfg(test)]
mod adopt_existing_tests;

#[cfg(test)]
mod injection_status_tests;

#[cfg(test)]
mod slots_tests;

#[cfg(test)]
mod send_input_gate_tests;

// #6194: a stop somebody asked for must survive both automatic resume paths.
#[cfg(test)]
mod stop_cause_tests;

// #13833: the finish fact, its writer and its keep guard.
#[cfg(test)]
mod run_finished_tests;

// #10476: the bridge-recorded parent link loads, persists and re-saves cleanly.
#[cfg(test)]
mod parent_session_tests;

// #8935: a stale record never tears down a live session that reused its name.
#[cfg(test)]
mod runtime_identity_tests;

/// Shared real-git fixtures for the #4091 dirty-worktree-guard tests, used by
/// both `worktree_safety::worktree_safety_tests` and `prune::orphan_tests`.
#[cfg(test)]
pub(crate) mod worktree_git_fixture;

/// Real tmux driver adapter — only available when the `daemon` feature (and thus
/// the daemon's `TmuxDriver`) is compiled in.
#[cfg(feature = "daemon")]
pub mod real_tmux;

pub use architect_floor::{ArchitectFloor, KillVerdict, SidecarRole};
pub use architect_register::{
    ArchitectRegistration, BindingVerifier, RegisterError, RegisteredSession, RegistrationReport,
};
pub use blocked_prompt::BlockedPrompt;
pub use box_residual::BoxResidual;
pub use decision::{AnswerClaim, AnswerOutcome, Claim, DecisionAnswer, DecisionId};
pub use injection_status::InjectionStatus;
pub use manager::{ManagedError, ManagedTmuxDriver, ReconcileReport, SessionManager};
pub use prune::{MAX_EPHEMERAL_AGE_HOURS, PruneAction, PruneFilter, PruneOutcome, PrunedSession};
pub use record::{ManagedSessionId, ManagedSessionState, RecordError, SessionRecord, StopCause};
pub use relay_gate::SendOrigin;
pub use retention::{
    RetentionDebounce, RetentionOutcome, RetentionVerdict, TERMINAL_RECORD_RETENTION_DAYS,
    retention_verdict,
};
pub use runtime_identity::RuntimeTeardown;
pub use session_guard::TmuxSessionGuard;
pub use session_kind::SessionKind;
pub use slots::{NumberedSlot, SlotRegistry};
pub use stop::StopReport;
pub use store::{SessionStore, StoreDegradation, StoreError};
pub use submit_probe::{SubmitOutcome, SubmitState, classify_submit};
pub use task_inject::should_inject_task;
pub use worktree_claude_registry::host_claude_config_roots;
pub use worktree_safety::{DirtyWorktree, DirtyWorktreePolicy};

#[cfg(feature = "daemon")]
pub use real_tmux::RealTmuxDriver;

// FakeNoopTmuxDriver is compiled unconditionally under `daemon` (not #[cfg(test)])
// so that integration tests in `tests/` can reference it via
// `DaemonState::with_root_isolated_managed`. It is never called in production.
#[cfg(feature = "daemon")]
pub use real_tmux::FakeNoopTmuxDriver;
// #12224: the live-root census that keeps a live session's root on disk.
#[cfg(test)]
mod live_roots_tests;
