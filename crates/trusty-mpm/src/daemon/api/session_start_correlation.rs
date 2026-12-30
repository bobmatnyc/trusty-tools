//! `SessionStart`/`SessionEnd` hook correlation: linking a Claude Code session
//! UUID to the right managed session record (#1744, #4337).
//!
//! Why: `api.rs` was at its frozen 1272-SLOC allowlist budget
//! (`.line-cap-allowlist.tsv`); adding the #4337 re-sync logic there would
//! have breached it. This cluster — `correlate_session_start`,
//! `handle_session_end`, and the pure `session_end_pane_still_live` gate it
//! uses — is cohesive and self-contained (both hook handlers, called only
//! from `ingest_hook`), so it moves out wholesale, mirroring how
//! `control_routes.rs` / `claude_config_routes.rs` already keep `api.rs`
//! focused on routing.
//! What: two `pub(super)` async fns wired into `api::ingest_hook`'s
//! `SessionStart`/`SessionEnd` branches, plus the private pure liveness gate.
//! Test: the `#[cfg(test)]` suite in `api_tests.rs` (brought into scope there
//! via `api.rs`'s `use session_start_correlation::*;` and `use super::*;`).

use std::sync::Arc;

use crate::core::channels_taint;
use crate::daemon::state::DaemonState;

/// Link a `SessionStart` Claude session UUID to the right managed session record.
///
/// Why (#1744): when `resume` calls `spawn_resume` with `--resume <id>`, it needs
/// the Claude Code internal session UUID persisted on the `SessionRecord`. The only
/// reliable source is the `SessionStart` hook, which fires as Claude Code starts
/// and delivers `CLAUDE_SESSION_ID` via the environment. The hook handler
/// (`tm hook`) now also embeds the caller's `cwd` in the payload (issue #1744);
/// this function uses that `cwd` to find the Active managed session running in that
/// directory and persists the UUID.
/// What: extracts `cwd` from `payload["cwd"]`; canonicalizes it and each record's
/// `workspace_path`/`cwd` (falling back to raw path on error so macOS
/// `/private/tmp` ↔ `/tmp` symlinks resolve); finds Active managed sessions whose
/// path matches, leaving out Architect helpers (#10751), which run no `claude`.
/// If more than one Active session matches the cwd (ambiguous) the
/// correlation is skipped with a warning to avoid mis-attribution. Single match →
/// `SessionManager::set_claude_session_id`. Best-effort — failures are logged and
/// silently swallowed so a missing correlation never blocks the hook response.
/// #8433: the one exception is the channel-taint re-apply
/// ([`reapply_channel_taint`]) over every non-terminal record at the cwd,
/// whose failure is the `Err` returned whatever the correlation does.
///
/// # Subagent overwrite guard + re-sync (#4337)
///
/// A subagent dispatched from a managed session's own pane (native `Task`/
/// `Agent` tool, or any other `claude` invocation that happens to share the
/// PM's cwd) is its OWN top-level Claude Code process from Claude Code's point
/// of view: it gets its own internal session UUID and fires its own
/// `SessionStart`, which lands here with the SAME `cwd` as the PM's managed
/// session — because trusty-mpm never registers a subagent as its own managed
/// session, cwd-matching alone finds exactly one (the PM's) record, the
/// pre-#4337 ambiguity guard above never triggers, and the subagent's id
/// could silently clobber the PM's own. The next in-place `--resume` would
/// then resume the SUBAGENT's transcript instead of the PM's conversation.
///
/// The fix: once a record already carries a `claude_session_id`, a
/// `SessionStart` reporting a DIFFERENT id for the same cwd is accepted ONLY
/// when the STORED id no longer resolves to a live session transcript
/// ([`stored_id_still_live`], reusing the exact staleness check
/// `runtime::claude_code::session_id_exists` the resume path already trusts
/// for the same question) — otherwise it is refused and logged. A subagent's
/// own transcript DOES exist and is live for as long as it runs, so its
/// report is refused; a genuinely stale id (the prior conversation's
/// transcript was pruned, or it never made it to disk) is accepted, so the
/// record can recover. The common case — the prior conversation cleanly
/// ending — is handled even earlier and more precisely by
/// [`handle_session_end`] marking the id ended (#14511; and by
/// `SessionManager::mark_reactivated`, #4337, clearing it on an in-place
/// reactivate), so this staleness check is the residual, narrower safety net
/// for when that mark did not happen (a crash, a missed hook, or a request
/// that raced ahead of it).
/// Test: `session_start_hook_correlates_claude_id`,
/// `session_start_hook_still_refuses_a_live_subagent_id`,
/// `session_start_hook_reasserting_same_id_is_a_noop`,
/// `session_start_hook_re_correlates_a_stale_id` in `api_tests.rs`;
/// `session_start_same_id_reapply_failure_still_fails`;
/// `architect_clear_moves_the_conversation_record_to_the_new_id` (#10594);
/// `session_start_links_the_architect_beside_its_poller_without_error`,
/// `session_start_still_refuses_two_claude_sessions_in_one_cwd` (#10751).
pub(crate) async fn correlate_session_start(
    state: &Arc<DaemonState>,
    claude_session_id: &str,
    payload: &serde_json::Value,
) -> Result<(), String> {
    let cwd_str = match payload["cwd"].as_str() {
        Some(s) if !s.is_empty() => s,
        _ => return Ok(()),
    };
    // Canonicalize hook cwd (resolves /tmp ↔ /private/tmp on macOS).
    let hook_cwd =
        std::fs::canonicalize(cwd_str).unwrap_or_else(|_| std::path::PathBuf::from(cwd_str));

    // #10594: `/clear` in the Architect starts a new conversation whose old
    // transcript stays live, so the #4337 guard below cannot see it; the
    // Architect's own record follows it here, keyed on its directory.
    // Best-effort, like the correlation: a failure is logged, never returned.
    match crate::core::architect_conversation::follow_clear(
        state.framework_root(),
        &hook_cwd,
        claude_session_id,
        payload["source"].as_str(),
    ) {
        Ok(true) => tracing::info!(
            claude_session_id = %claude_session_id,
            "SessionStart(clear): Architect conversation record moved to the new id (#10594)"
        ),
        Ok(false) => {}
        Err(e) => {
            tracing::warn!("SessionStart(clear): Architect conversation record not updated: {e}")
        }
    }

    let mgr = state.session_manager().await;
    let records = mgr.list().await;

    // Every non-terminal managed session working in this cwd.
    let at_cwd: Vec<_> = records
        .iter()
        .filter(|r| !r.state.is_terminal() && works_in(r, &hook_cwd))
        .collect();
    // #8433 (Dfc, D09): taint the new id before the event is acknowledged;
    // a failure is returned so the hook call fails, never logged and dropped.
    // Critic HIGH 1: a `Stopped` record keeps its mark (only a deliberate
    // stop retires it), so it is re-applied too, not only an `Active` one.
    let taint = reapply_channel_taint(state.user_home().as_deref(), &at_cwd, claude_session_id);
    // Collect ALL matching Active sessions to detect ambiguous cwd.
    // #10751: an Architect helper (`-poll`, `-collector`) runs no `claude` of
    // its own (registration refuses a helper pane that does), so it can never
    // own this id; counting it made every Architect start a false collision.
    let matched: Vec<_> = at_cwd
        .iter()
        .copied()
        .filter(|r| matches!(r.state, crate::session_manager::ManagedSessionState::Active))
        .filter(|r| r.kind != crate::session_manager::SessionKind::ArchitectAux)
        .collect();
    // #9879: a `tm prompt` id is never linked to a record sharing its cwd.
    // #14511: nor is an id another record at this cwd stores.
    if !crate::core::headless_prompt::payload_is_headless(payload)
        && settle_ended_conversations(&mgr, &at_cwd, &matched, claude_session_id).await
    {
        link_claude_session(state, &mgr, &matched, &hook_cwd, cwd_str, claude_session_id).await;
    }
    taint
}

/// Settle what a `SessionStart` says about the conversations already stored at
/// its directory; answers whether the id may be linked to an unmarked record.
///
/// Why (#14511): `SessionEnd` keeps the stored id, so an ended id stays on the
/// record. A start that cannot be attributed (a shared directory) may be the
/// successor of any ended conversation there, and must not leave the old one
/// to be resumed. A stopped neighbour also keeps its id, which must never move
/// to another session.
/// What: an id an `Active` match already stores un-marks that record. Any
/// other start that is ambiguous, or whose id a non-`Active` neighbour stores,
/// clears the ended ids of the `Active` matches; the neighbour case answers
/// `false`.
/// Test: `an_unattributed_start_forgets_an_ended_conversation_14511`,
/// `a_neighbours_stored_id_is_never_linked_14511`,
/// `sessions_in_one_directory_keep_their_own_conversations_14511`.
async fn settle_ended_conversations(
    mgr: &crate::session_manager::SessionManager,
    at_cwd: &[&crate::session_manager::SessionRecord],
    matched: &[&crate::session_manager::SessionRecord],
    claude_session_id: &str,
) -> bool {
    let stores = |r: &crate::session_manager::SessionRecord| {
        r.claude_session_id.as_deref() == Some(claude_session_id)
    };
    if let Some(own) = matched.iter().find(|r| stores(r)) {
        if own.conversation.ended
            && let Err(e) = mgr.set_claude_session_id(&own.id, claude_session_id).await
        {
            tracing::warn!(managed_id = %own.id, "SessionStart: ended mark not cleared: {e}");
        }
        return true;
    }
    let neighbour = at_cwd.iter().find(|r| stores(r));
    if neighbour.is_some() || matched.len() > 1 {
        for record in matched.iter().filter(|r| r.conversation.ended) {
            let Some(old) = record.claude_session_id.as_deref() else {
                continue;
            };
            tracing::warn!(
                managed_id = %record.id,
                claude_session_id = %old,
                "SessionStart: forgetting an ended conversation whose successor cannot be \
                 attributed (#14511)"
            );
            if let Err(e) = mgr.clear_claude_session_id_if(&record.id, old).await {
                tracing::warn!(managed_id = %record.id, "SessionStart: ended id not cleared: {e}");
            }
        }
    }
    if let Some(neighbour) = neighbour {
        tracing::warn!(
            holder = %neighbour.id,
            claude_session_id = %claude_session_id,
            "SessionStart: the id belongs to another session in this directory; not linked (#14511)"
        );
    }
    neighbour.is_none()
}

/// Whether `record` works in the canonical `hook_cwd`: its workspace or its
/// cwd, each canonicalized (falling back to the raw path).
fn works_in(record: &crate::session_manager::SessionRecord, hook_cwd: &std::path::Path) -> bool {
    let ws_canon = record
        .workspace_path
        .as_ref()
        .map(|p| std::fs::canonicalize(p).unwrap_or_else(|_| p.clone()));
    let cwd_canon = std::fs::canonicalize(&record.cwd).unwrap_or_else(|_| record.cwd.clone());
    ws_canon.as_deref() == Some(hook_cwd) || cwd_canon == hook_cwd
}

/// Persist `claude_session_id` on the one Active record in `matched` (#1744),
/// under the #4337 subagent-overwrite guard; best-effort, so it returns nothing.
async fn link_claude_session(
    state: &DaemonState,
    mgr: &crate::session_manager::SessionManager,
    matched: &[&crate::session_manager::SessionRecord],
    hook_cwd: &std::path::Path,
    cwd_str: &str,
    claude_session_id: &str,
) {
    match matched.len() {
        0 => {} // no Active managed session at this cwd — silent, not an error
        1 => {
            let record = matched[0];
            let id = record.id;

            if let Some(existing) = record.claude_session_id.as_deref() {
                if existing == claude_session_id {
                    return; // no-op: already correlated to this id
                }
                // #14511: an ended conversation always gives way.
                if !record.conversation.ended && stored_id_still_live(hook_cwd, existing) {
                    tracing::warn!(
                        managed_id = %id,
                        existing_claude_session_id = %existing,
                        reported_claude_session_id = %claude_session_id,
                        cwd = %cwd_str,
                        "SessionStart: refusing to overwrite a still-live claude_session_id \
                         with a different one — likely a subagent sharing this cwd, not the \
                         pane's top-level process (#4337)"
                    );
                    return;
                }
                tracing::info!(
                    managed_id = %id,
                    stale_claude_session_id = %existing,
                    claude_session_id = %claude_session_id,
                    cwd = %cwd_str,
                    "SessionStart: stored claude_session_id ended or no longer resolves to a \
                     live session — re-correlating to the new id (#4337)"
                );
            }

            match mgr.set_claude_session_id(&id, claude_session_id).await {
                Ok(()) => {
                    // #7617: the record holds only the CURRENT id, so every
                    // restart orphans the previous one's savings rows and the
                    // `💸` segment reads as a disappearance. The append-only
                    // sidecar is what lets the statusline fold across all of
                    // them. Best-effort — a link that cannot be written costs a
                    // status-bar figure, never a session start.
                    // #8545: the daemon's own root, never the process home.
                    crate::core::session_links::record_link(
                        state.framework_root(),
                        &id.to_string(),
                        claude_session_id,
                    );
                    tracing::info!(
                        managed_id = %id,
                        claude_session_id = %claude_session_id,
                        cwd = %cwd_str,
                        "SessionStart: linked Claude session to managed session (#1744)"
                    );
                }
                Err(e) => tracing::warn!(
                    managed_id = %id,
                    "SessionStart: failed to persist claude_session_id: {e}"
                ),
            }
        }
        n => {
            // #3764: escalated from `warn!` to `error!` — this collision was
            // the observed precursor state hours before the #3715 worktree
            // corruption incident, and at `warn!` it passed almost silently.
            // ERROR-level events are what `list_recent_errors`/`tm doctor`
            // surface to an operator; a silent `warn!` here meant the exact
            // shape that preceded real data loss had no operator-visible
            // signal at all. This does not change the SKIP behavior below —
            // attribution is still refused to avoid mis-assignment — only the
            // log level, which is now proportionate to what this state has
            // already once preceded.
            tracing::error!(
                cwd = %cwd_str,
                n,
                "SessionStart: {n} Active managed sessions share the same cwd — \
                 skipping claude_session_id attribution to avoid mis-assignment; this is a \
                 known precursor to cross-session worktree corruption (#3764, #1744, #3715)"
            );
        }
    }
}

/// Re-apply a tainted managed session's channel taint to a new Claude id.
///
/// Why (#8433, Dfc and D09): a tainted managed session keeps its taint across
/// a resume, `/clear` or compaction, so the id SessionStart reports must read
/// tainted before its first tool call. A failed write must fail the hook call,
/// so it is returned, never logged and dropped. A `SessionStart` refused as a
/// subagent's (#4337) is still re-applied: a `claude` started from a tainted
/// session's directory is tainted too.
/// What: `Ok` when no record matched. Otherwise, for each cwd-matched
/// non-terminal record (`Stopped` included, critic HIGH 1),
/// [`channels_taint::reapply`] under `home`; an unknown home, an unreadable
/// mark or a failed write is an `Err` naming the record. #9877: `reapply`
/// first records the id in the record's seen list, marked or not, so a later
/// delivery to a record still pinned to an old id taints this one too.
/// Test: `session_start_with_new_id_reapplies_taint_for_tainted_managed_session`,
/// `session_start_for_untainted_managed_session_writes_nothing`,
/// `reapply_failure_fails_session_start_hook_and_egress_denies`,
/// `session_start_in_stopped_tainted_session_reapplies`,
/// `reapply_with_an_unknown_home_fails`,
/// `lost_session_end_new_id_is_tainted_before_the_send`.
fn reapply_channel_taint(
    home: Option<&std::path::Path>,
    matched: &[&crate::session_manager::SessionRecord],
    claude_session_id: &str,
) -> Result<(), String> {
    if matched.is_empty() {
        return Ok(());
    }
    let Some(home) = home else {
        return Err("the daemon's home is unknown, so it cannot re-apply a channel taint".into());
    };
    let dir = channels_taint::taint_dir(home);
    for record in matched {
        let managed = record.id.to_string();
        match channels_taint::reapply(&dir, &managed, claude_session_id) {
            Ok(true) => tracing::info!(
                managed_id = %managed,
                claude_session_id,
                "SessionStart: channel taint re-applied to the new Claude session (#8433)"
            ),
            Ok(false) => {}
            Err(e) => {
                tracing::error!(
                    managed_id = %managed,
                    claude_session_id,
                    "SessionStart: channel taint re-apply failed (#8433): {e}"
                );
                return Err(format!(
                    "channel taint re-apply failed for managed session {managed} (#8433): {e}"
                ));
            }
        }
    }
    Ok(())
}

/// Whether a previously-stored `claude_session_id` still resolves to a live
/// Claude Code session transcript for `cwd` (#4337 re-sync gate).
///
/// Why: reuses `runtime::claude_code::session_id_exists` — the SAME
/// staleness check `spawn_resume` already trusts before honoring a stored id
/// with `--resume` — so the two call sites can never disagree about what
/// "stale" means. A subagent's transcript exists and is live for as long as
/// it runs, so this returns `true` for it; a genuinely stale id (pruned,
/// moved, or never flushed to disk) returns `false`.
/// What: resolves the managed `CLAUDE_CONFIG_DIR` via
/// [`crate::core::trusty_tools_config::managed_claude_config_dir`] and
/// delegates to [`crate::runtime::session_id_exists`].
/// Test: `session_start_hook_re_correlates_a_stale_id`,
/// `session_start_hook_still_refuses_a_live_subagent_id` in `api_tests.rs`.
fn stored_id_still_live(cwd: &std::path::Path, id: &str) -> bool {
    let config_dir = crate::core::trusty_tools_config::managed_claude_config_dir();
    crate::runtime::session_id_exists(cwd, config_dir.as_deref(), id)
}

/// Pure decision: should `handle_session_end` DEFER its `Stopped` transition
/// because the record's own tmux pane still shows a live runtime? (#2454)
///
/// Why: `SessionEnd` firing is Claude Code self-reporting that its session is
/// "ending / being torn down" ([`crate::core::hook::HookEvent::SessionEnd`])
/// — NOT proof the OS process (and therefore the tmux pane) has already fully
/// exited; the hook POST can race the pane's actual fall-back to a bare idle
/// shell. `SessionManager::resume` decides pane reuse purely on
/// `tmux.session_exists()`, so flipping the record to `Stopped` while the
/// pane is still occupied could let a `resume` (manual or the auto-resume
/// supervisor) type into a pane the outgoing runtime hasn't relinquished yet.
/// This reuses the EXACT SAME classification the 60-second runtime-exit
/// reaper already trusts for this question —
/// [`crate::daemon::runtime_reap::session_has_live_pane`] (any-pane-live
/// aggregation over the idle-shell allowlist and the [`ChildLivenessProbe`]
/// fail-closed gate) — instead of inventing a second one, so the two call
/// sites can never disagree about what "exited" means.
/// What: delegates directly to
/// [`session_has_live_pane`](crate::daemon::runtime_reap::session_has_live_pane),
/// which returns `true` (defer) when ANY pane whose `session_name` matches
/// `tmux_name` is NOT yet exited. Fixed by #2463: this previously used
/// `panes.iter().find(...)` — the FIRST matching pane only — which
/// misclassified a manually-split, multi-pane managed session as idle
/// whenever `tmux list-panes -a` happened to return an idle pane ahead of a
/// live one. When no matching pane is found (already gone, or tmux/pane
/// enumeration was unavailable and `panes` is empty) this returns `false`
/// (proceed) — there is nothing to protect from a destructive teardown here,
/// since `mark_runtime_exited_stopped` never touches the pane either way; a
/// genuinely vanished session is left to the #1744 reaper as before. Pure —
/// no I/O — so it is unit-testable without a live tmux.
/// Test: `session_end_pane_still_live_true_for_running_agent`,
/// `session_end_pane_still_live_false_for_idle_shell`,
/// `session_end_pane_still_live_false_when_pane_missing`,
/// `session_end_pane_still_live_true_when_any_of_multiple_panes_live`,
/// `session_end_pane_still_live_false_when_all_of_multiple_panes_idle` in
/// `api_tests.rs`.
pub(super) fn session_end_pane_still_live(
    tmux_name: &str,
    panes: &[crate::daemon::orphan_gc::PaneInfo],
    probe: &dyn crate::daemon::orphan_gc::ChildLivenessProbe,
) -> bool {
    crate::daemon::runtime_reap::session_has_live_pane(tmux_name, panes, probe)
}

/// What the `SessionEnd` gate learned about the session's pane (#14511).
///
/// Why: "defer the stop" and "the pane is still there" are different answers.
/// An unreachable server defers but proves nothing, and only a pane that a live
/// server listed proves that the conversation ended by itself and not with
/// its tmux server.
/// Test: `the_session_end_gate_reads_the_workspace_server_11175`,
/// `an_unroutable_socket_defers_without_running_tmux_11175`,
/// `a_hung_workspace_server_lets_the_stop_proceed_in_time_11175`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SessionEndPane {
    /// A live server listed the pane, and it still shows a runtime.
    Running,
    /// A live server listed the pane, and it is an idle shell.
    Idle,
    /// No pane was listed: it is gone, its server is gone, tmux is absent, or
    /// the listing failed or outlived its budget.
    NotSeen,
    /// The record's server cannot be named from here; no tmux ran.
    Unreachable,
}

impl SessionEndPane {
    /// Whether the Stopped transition waits for the reaper (#2454, #11175).
    pub(super) fn defers(self) -> bool {
        matches!(self, Self::Running | Self::Unreachable)
    }

    /// Whether a live server proved the pane is still there.
    fn proven_live(self) -> bool {
        matches!(self, Self::Running | Self::Idle)
    }
}

/// What the `SessionEnd` gate reads of the session's pane (#2454, #11175).
///
/// Why: a session on a `tm-ws-*` workspace server has no pane on the default
/// server, so a default-server listing found nothing and stopped a record
/// whose pane still ran its runtime (#11175).
/// What: [`session_end_pane_in`] over this process's tmux socket directory.
/// Test: `the_session_end_gate_reads_the_workspace_server_11175`.
pub(super) fn session_end_pane(
    tmux_name: &str,
    socket: Option<&std::path::Path>,
    probe: &dyn crate::daemon::orphan_gc::ChildLivenessProbe,
) -> SessionEndPane {
    let socket_dir = crate::core::tmux_server::ambient_socket_dir();
    // #12427: the production gate always lists within the fixed probe budget.
    let budget = crate::core::tmux_server::PROBE_BUDGET;
    session_end_pane_in(tmux_name, socket, &socket_dir, probe, budget)
}

/// [`session_end_pane`] with the workspace servers in `socket_dir`.
///
/// Why (#12427): `budget` is a parameter so the test that proves the gate
/// reads the workspace server does not depend on wall-clock headroom.
/// What: lists the panes on the server `socket` names
/// ([`crate::core::tmux_server::server_of_socket`]) and applies
/// [`session_end_pane_still_live`]. A workspace server is listed through
/// [`crate::daemon::orphan_gc_servers::list_server_panes_within`], bounded by
/// `budget` (production: the probe budget), so a hung server cannot hold the
/// caller. A socket outside `socket_dir` is [`SessionEndPane::Unreachable`]
/// and runs no tmux: the record stays `Active`, and the managed reaper stops
/// it only once its server is gone. tmux absent, a failed listing, or one that
/// outlives the budget is [`SessionEndPane::NotSeen`], so the stop proceeds.
/// Test: `the_session_end_gate_reads_the_workspace_server_11175`,
/// `an_unroutable_socket_defers_without_running_tmux_11175`,
/// `a_hung_workspace_server_lets_the_stop_proceed_in_time_11175`.
pub(super) fn session_end_pane_in(
    tmux_name: &str,
    socket: Option<&std::path::Path>,
    socket_dir: &std::path::Path,
    probe: &dyn crate::daemon::orphan_gc::ChildLivenessProbe,
    budget: std::time::Duration,
) -> SessionEndPane {
    let server = match crate::core::tmux_server::server_of_socket(socket, socket_dir) {
        Ok(server) => server,
        Err(e) => {
            tracing::warn!("#11175: SessionEnd gate for {tmux_name} deferred — {e}");
            return SessionEndPane::Unreachable;
        }
    };
    let Ok(driver) = crate::daemon::tmux::TmuxDriver::discover() else {
        return SessionEndPane::NotSeen;
    };
    let panes = match server.as_deref() {
        // #12427: bounded by the caller's budget, PROBE_BUDGET in production.
        Some(server) => crate::daemon::orphan_gc_servers::list_server_panes_within(
            &driver, socket_dir, server, budget,
        ),
        None => driver.list_managed_panes().ok(),
    };
    match panes {
        Some(panes) if session_end_pane_still_live(tmux_name, &panes, probe) => {
            SessionEndPane::Running
        }
        Some(panes) if panes.iter().any(|p| p.session_name == tmux_name) => SessionEndPane::Idle,
        _ => SessionEndPane::NotSeen,
    }
}

/// Immediately mark a managed session Stopped on `SessionEnd`, WITHOUT killing
/// its tmux pane (#2454).
///
/// Why (#1744, revised #2454): without this, a managed session that exits
/// ungracefully (tmux pane killed, terminal closed) stays `Active` in the store
/// until the 60-second reap loop fires. On `SessionEnd`, Claude Code's internal
/// session has already ended; marking the managed session `Stopped` immediately
/// keeps the daemon's view consistent and lets the operator see the correct
/// state right away. This originally called [`SessionManager::stop`], which is
/// the EXPLICIT-stop contract (`tm session stop`) and therefore also
/// `graceful_terminate_runtime`s / `kill_session`s the tmux pane — but a
/// `SessionEnd` correlation is a self-healing state reconcile, not a
/// human/client teardown request, exactly like the 60-second runtime-exit
/// reaper (see [`crate::daemon::runtime_reap`] #2023 A). Routing it through
/// `stop` could destroy a pane the operator was still attached to, purely
/// because the daemon correlated the exit a few hundred milliseconds before
/// they noticed. This now mirrors the reaper and calls
/// [`SessionManager::mark_runtime_exited_stopped`] instead, leaving the pane
/// alive. It also gates that transition behind
/// [`session_end_pane_still_live`] (#2454 follow-up): the hook can race the
/// pane's actual teardown, so if the pane is found and still shows a live
/// runtime the transition is DEFERRED for this hook receipt — the 60-second
/// reaper will pick the session up once its pane is genuinely idle. This gate
/// is best-effort: it needs a real `tmux` binary to enumerate panes, so on a
/// host with no `tmux` (or a `list_managed_panes` failure) it fails OPEN and
/// proceeds with the transition unchecked, same as pre-gate behavior.
///
/// #4337, #14511: BEFORE that pane-liveness gate, this marks the stored
/// conversation ended via `SessionManager::mark_conversation_ended_if` (exact
/// match, so a fresher correlation is never touched). A killed tmux server also
/// ends in a `SessionEnd`, and the relaunch that follows resumes by that id, so
/// the id stays unless the gate proves the pane live. A pane that outlives its
/// conversation (`/clear`, a nested `claude`, a normal exit into the shell)
/// was not lost with its server: the id is cleared then, whether or not a
/// `SessionStart` for a successor ever arrives. A state the gate could not read
/// proves nothing and keeps the id; the mark lets the record's NEXT
/// `SessionStart` replace it in [`correlate_session_start`] although the old
/// transcript still resolves.
/// What: searches Active managed sessions for one whose `claude_session_id`
/// matches the hook's `session_id`. If found, marks it ended (best-effort),
/// then best-effort reads its pane with [`session_end_pane`]. A pane proven
/// live clears the ended id. A pane still running a runtime, or one that cannot
/// be reached, logs and returns WITHOUT transitioning. Otherwise calls
/// `SessionManager::mark_runtime_exited_stopped`, which marks the record
/// `Stopped` and persists WITHOUT calling `graceful_terminate_runtime` /
/// `kill_session`. Best-effort — failures are logged and swallowed so the
/// hook response is unaffected.
/// Test: `session_end_hook_marks_managed_stopped` and
/// `session_end_hook_does_not_kill_pane` in `api_tests.rs` cover the
/// transition itself (tmux is unavailable/pane-not-found in that harness, so
/// the gate fails open); the gate's own decision logic is covered by the
/// `session_end_pane_still_live_*` unit tests above;
/// `session_end_hook_keeps_the_id_until_the_next_start_replaces_it` covers the ended mark;
/// `a_cleared_conversation_whose_successor_is_unknown_is_not_resumed_14511`,
/// `a_normal_exit_into_a_live_shell_forgets_the_conversation_14511`,
/// `an_unreadable_pane_never_forgets_the_conversation_14511` and
/// `a_late_session_end_during_a_relaunch_keeps_the_conversation_14511` cover when it is cleared;
/// `an_http_session_end_leaves_the_sessions_delegations_live_8980` covers
/// that this function stales no delegation.
pub(crate) async fn handle_session_end(state: &Arc<DaemonState>, claude_session_id: &str) {
    // #8980: the #6797 stale of this session's live delegations moved to
    // `delegation_repair_caller::stale_on_owner_session_end`, which runs only
    // for a socket `SessionEnd` sent from under the session's own bound
    // `claude`. Here it ran for any caller that named the id, over HTTP too.
    // A proven socket SessionEnd has already staled them, so any still live
    // here were skipped: say so once.
    if let Ok(uuid) = uuid::Uuid::parse_str(claude_session_id) {
        let session = crate::core::session::SessionId(uuid);
        let live = state
            .all_delegations()
            .iter()
            .filter(|d| d.session == session && d.status.is_live())
            .count();
        if live > 0 {
            tracing::info!(
                claude_session_id = %claude_session_id,
                live,
                "SessionEnd left the session's live delegation records as they were: only a \
                 socket SessionEnd from the session's own claude stales them (#8980)"
            );
        }
    }
    let mgr = state.session_manager().await;
    let records = mgr.list().await;
    let matched = records.iter().find(|r| {
        matches!(r.state, crate::session_manager::ManagedSessionState::Active)
            && r.claude_session_id.as_deref() == Some(claude_session_id)
    });
    if let Some(r) = matched {
        let id = r.id;
        let tmux_name = r.tmux_name.clone();
        let tmux_socket = r.tmux_socket.clone();

        // #14511: mark the id ended before the slow gate, so a SessionStart
        // that arrives during it may replace the id (#4337).
        if let Err(e) = mgr.mark_conversation_ended_if(&id, claude_session_id).await {
            tracing::warn!(
                managed_id = %id,
                "SessionEnd: failed to mark the conversation ended: {e}"
            );
        }

        // #2454: best-effort gate — defer if the pane still shows a live
        // runtime. Fails open (proceeds) when tmux is unavailable or pane
        // enumeration fails, matching the transition's own non-destructive
        // nature (nothing here ever touches the pane regardless).
        // #11175: tmux subprocesses; off the async worker.
        let gate_name = tmux_name.clone();
        let pane = tokio::task::spawn_blocking(move || {
            session_end_pane(
                &gate_name,
                tmux_socket.as_deref(),
                &crate::daemon::orphan_gc::ProcessTreeProbe,
            )
        })
        .await
        .unwrap_or(SessionEndPane::NotSeen);
        // #14511: the pane outlived the conversation, so no server loss ended
        // it. Forget it, or a later loss would resume it. An unknown state
        // never clears the id, nor does the pane a relaunch just recreated.
        if pane.proven_live()
            && !mgr.is_resume_in_flight(&id)
            && let Err(e) = mgr.clear_claude_session_id_if(&id, claude_session_id).await
        {
            tracing::warn!(managed_id = %id, "SessionEnd: ended id not cleared: {e}");
        }
        if pane.defers() {
            tracing::info!(
                managed_id = %id,
                claude_session_id = %claude_session_id,
                name = %tmux_name,
                "SessionEnd: deferring Stopped transition — pane still shows a live runtime or cannot be reached (#2454); the 60s reaper will retry once idle"
            );
            return;
        }

        match mgr.mark_runtime_exited_stopped(&id).await {
            Ok(_) => tracing::info!(
                managed_id = %id,
                claude_session_id = %claude_session_id,
                "SessionEnd: marked managed session Stopped immediately (#1744, pane left alive #2454)"
            ),
            Err(e) => tracing::warn!(
                managed_id = %id,
                "SessionEnd: failed to mark managed session Stopped: {e}"
            ),
        }
    }
}

#[cfg(test)]
#[path = "session_start_clear_tests.rs"]
mod clear_tests;
#[cfg(test)]
#[path = "session_start_helper_tests.rs"]
mod helper_tests;
#[cfg(test)]
#[path = "session_start_taint_tests.rs"]
mod taint_tests;

#[cfg(test)]
#[path = "session_end_server_tests.rs"]
mod session_end_server_tests;
