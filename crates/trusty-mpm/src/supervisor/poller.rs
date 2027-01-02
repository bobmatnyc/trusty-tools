//! The fleet sweeps: auto-resume `stopped` sessions, classify idle `active` ones.
//!
//! Why: each sweep must be a single, testable unit so we can assert "N stopped
//! sessions get resumed" without spinning real timers. This module holds those
//! units — pure-ish async functions over the [`SessionManager`], returning a
//! [`TickReport`] of what they did.
//! What: [`resume_sweep`] auto-resumes each `stopped` session whose stop nobody
//! asked for — a session an operator stopped or killed is left down (#6194).
//! #10356 (owner ruling D74): the DAEMON runs it
//! (`crate::daemon::auto_resume_loop`), because only the daemon installs the
//! runtime relauncher. [`run_tick`] is the `tm supervisor` sweep: it reads
//! each `active` session's screen with fixed rules
//! ([`crate::activity::rules`]) and mirrors the verdict into the record's
//! `blocked_prompt` (#8393). #14600: it calls no model and takes none. It no
//! longer resumes anything. Neither
//! sweep answers or clears a `pending_decision`.
//! Test: `tick_auto_resumes_stopped`, `tick_skips_resume_when_disabled`,
//! `tick_fleet_of_n_resumed`, `tick_classifies_active`,
//! `tick_never_answers_pending_decision`,
//! `tick_never_resumes_a_deliberately_stopped_session`,
//! `tick_still_resumes_a_session_whose_runtime_exited`,
//! `a_blocked_verdict_raises_a_pending_decision` in `super::tests`, and
//! `rule_sweep_tests.rs`.

use std::collections::HashSet;
use std::sync::Arc;

use tracing::{debug, error, info, warn};

use crate::activity::{ActivityState, classify_screen};
use crate::session_manager::manager::ManagedError;
use crate::session_manager::{ManagedSessionState, SessionManager, SessionRecord};

use super::blocked_flag::{self, FlagChange, UnknownStreaks};
use super::config::SupervisorConfig;

/// Rows of scrollback one capture reads on top of the whole visible pane
/// (`capture-pane -p -S -60`).
const SCREEN_LINES: usize = 60;

/// What a single fleet sweep observed and changed.
///
/// Why: the loop accumulates these into the supervisor's run stats, and tests
/// assert on them directly; returning a struct (rather than mutating shared
/// state) keeps [`run_tick`] easy to reason about and verify.
/// What: counts of sessions seen, resumed, resume-failures, and classified, plus
/// the ids that were resumed (for logging / assertions). #14600: and what the
/// rules settled and changed.
/// Test: returned and asserted by every `tick_*` test.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TickReport {
    /// Total session records observed this sweep.
    pub observed: usize,
    /// Stringified ids of sessions auto-resumed this sweep.
    pub resumed: Vec<String>,
    /// Number of resume attempts that failed this sweep.
    pub resume_failures: usize,
    /// Number of `active` sessions whose screen was read and handled this
    /// sweep: `settled` plus `unclear`.
    pub classified: usize,
    /// #14600: `active` sessions the sweep looked at, those whose capture or
    /// record write failed included.
    pub checked: usize,
    /// #14600: sessions a rule settled.
    pub settled: usize,
    /// #14600: sessions no rule matched (`Unknown`).
    pub unclear: usize,
    /// #14600: `blocked_prompt` flags set, or replaced by a new question.
    pub flags_set: usize,
    /// #14600: flags cleared because the prompt left the screen.
    pub flags_cleared: usize,
    /// #14600: flags cleared after ten unclear screens in a row.
    pub flags_expired: usize,
}

/// Run one auto-resume sweep against the session manager.
///
/// Why: #10356 (owner ruling D74) — the daemon owns auto-resume, because only
/// the daemon installs the runtime relauncher a resume needs. This is the unit
/// its loop runs, kept free of timers so tests drive it directly.
/// What: lists all sessions; for each `Stopped` one, resumes it when
/// `cfg.auto_resume` is true AND
/// [`SessionRecord::is_auto_resumable`](crate::session_manager::SessionRecord::is_auto_resumable)
/// agrees the stop was not asked for (#6194). See [`resume_one`] for how each
/// outcome is settled. Returns a [`TickReport`] with nothing classified.
/// Test: `tick_auto_resumes_stopped`, `tick_skips_resume_when_disabled`,
/// `tick_fleet_of_n_resumed`, `tick_never_resumes_a_deliberately_stopped_session`,
/// `tick_still_resumes_a_session_whose_runtime_exited` (#6194),
/// `one_failed_auto_resume_appends_exactly_one_error_note`.
pub async fn resume_sweep(mgr: &Arc<SessionManager>, cfg: &SupervisorConfig) -> TickReport {
    // #8233 review round 2 (finding 4): the launch specs this sweep's relaunches
    // write are reaped on the daemon's own heartbeat too.
    crate::runtime::launch_spec::reap_orphans();
    let records = mgr.list().await;
    let mut report = TickReport {
        observed: records.len(),
        ..Default::default()
    };
    if !cfg.auto_resume {
        return report;
    }
    for record in records {
        if record.state == ManagedSessionState::Stopped && record.is_auto_resumable() {
            resume_one(mgr, cfg, &record, &mut report).await;
        }
    }
    debug!(
        observed = report.observed,
        resumed = report.resumed.len(),
        resume_failures = report.resume_failures,
        "auto-resume: sweep complete"
    );
    report
}

/// Auto-resume one eligible `Stopped` session and settle the outcome.
///
/// What: calls `resume_auto` (#6568: the automatic path stamps the breaker),
/// bounded by `cfg.step_timeout` (#8335; an expired resume counts as a failure
/// and is retried next sweep). `Ok` counts a resume. `ResumeInFlight` (#8233)
/// is skipped without a failure. `AutoResumeRecorded` is counted but not
/// re-marked. `AutoResumeRefused` (#14317) is counted and leaves the record
/// alone. Any other error goes to [`settle_failed_resume`].
/// Test: as [`resume_sweep`].
async fn resume_one(
    mgr: &Arc<SessionManager>,
    cfg: &SupervisorConfig,
    record: &SessionRecord,
    report: &mut TickReport,
) {
    let resume = mgr.resume_auto(&record.id);
    let Some(outcome) = step_bounded(cfg, "resume_auto", record, resume).await else {
        report.resume_failures += 1;
        return;
    };
    match outcome {
        Ok(_) => {
            info!(
                id = %record.id,
                name = %record.tmux_name,
                "auto-resume: resumed stopped session; launch verified"
            );
            report.resumed.push(record.id.to_string());
        }
        // #8233 item 4: another path is mid-resume on this session.
        // Nothing failed, so the sweep neither errors the record nor counts a
        // failure — it leaves the session to the writer that holds it.
        Err(ManagedError::ResumeInFlight(_)) => {
            info!(
                id = %record.id,
                name = %record.tmux_name,
                "auto-resume: another path is resuming this session; skipping this sweep"
            );
        }
        // #8233 round 3, finding 3: `resume_auto` already marked the record
        // errored with this very message. Counting the failure is right;
        // appending a SECOND `[error: …]` note to the task is not.
        Err(ManagedError::AutoResumeRecorded(msg)) => {
            error!(
                id = %record.id,
                name = %record.tmux_name,
                "auto-resume: failed (already recorded on the record): {msg}"
            );
            report.resume_failures += 1;
        }
        // #14317: the resume counter refused, and `resume_auto` already
        // warned its alert on the park target. The record is left as it is.
        Err(ManagedError::AutoResumeRefused(_)) => report.resume_failures += 1,
        Err(e) => settle_failed_resume(mgr, record, e, report).await,
    }
}

/// Run a single `tm supervisor` sweep against the session manager.
///
/// Why: this is the supervisor's heartbeat. Factoring it out of the timer loop
/// makes it unit-testable with a fake tmux driver and zero real time elapsed.
/// What: lists all sessions via `mgr.list()`; for each `Active` session, when
/// `cfg.classify_idle` is true, reads its screen with fixed rules and mirrors
/// the verdict into `blocked_prompt` ([`blocked_flag::apply`]), which the
/// metrics surface. #14600: no model takes part, so none is a parameter;
/// `streaks` carries the unknown counts from sweep to sweep. #10356 (owner
/// ruling D74): it no longer resumes a `Stopped` session — [`resume_sweep`] in
/// the daemon does. Never answers or clears a `pending_decision`. Logs one
/// summary line and returns a [`TickReport`]. #8335: each session is bounded
/// by `cfg.step_timeout` ([`step_bounded`]).
/// Test: `tick_classifies_active`, `tick_never_answers_pending_decision`,
/// `the_supervisor_tick_no_longer_resumes`, `each_sweep_logs_its_counts`, and
/// `rule_sweep_tests.rs`.
pub async fn run_tick(
    mgr: &Arc<SessionManager>,
    cfg: &SupervisorConfig,
    streaks: &UnknownStreaks,
) -> TickReport {
    // #8233 review round 2 (finding 4): a spec abandoned by a launch nobody was
    // around to finish holds `GH_TOKEN` and `CLAUDE_CODE_OAUTH_TOKEN` in
    // cleartext, and `LaunchSpec::write_in`'s own sweep only runs when a NEXT
    // launch arrives. Tying it to the heartbeat makes reaping depend on the
    // daemon being alive rather than on a launch happening.
    crate::runtime::launch_spec::reap_orphans();
    let records = mgr.list().await;
    let mut report = TickReport {
        observed: records.len(),
        ..Default::default()
    };
    let active: Vec<SessionRecord> = records
        .into_iter()
        .filter(|r| r.state == ManagedSessionState::Active)
        .collect();
    streaks.keep_only(&active.iter().map(|r| r.id).collect::<HashSet<_>>());

    if cfg.classify_idle {
        for record in &active {
            report.checked += 1;
            // #8335: bounded per session, like `resume_auto` in `resume_one`.
            let classify = classify_active(mgr, streaks, &record.id, &record.tmux_name);
            if let Some(Some((state, change))) =
                step_bounded(cfg, "classify", record, classify).await
            {
                report.count(&state, change);
            }
        }
    }

    // #14600: one line per sweep. The zero is a fact of the code, not a
    // counter: `the_sweep_reaches_only_listed_code` holds it.
    info!(
        "supervisor: sweep complete: sessions checked: {}, settled by rule: {}, unclear: {}, \
         flags set: {}, flags cleared: {}, flags expired: {}, model calls: 0",
        report.checked,
        report.settled,
        report.unclear,
        report.flags_set,
        report.flags_cleared,
        report.flags_expired,
    );
    report
}

impl TickReport {
    /// Count one handled session (#14600).
    fn count(&mut self, state: &ActivityState, change: FlagChange) {
        self.classified += 1;
        match state {
            ActivityState::Unknown => self.unclear += 1,
            _ => self.settled += 1,
        }
        match change {
            FlagChange::Unchanged => {}
            FlagChange::Set => self.flags_set += 1,
            FlagChange::Cleared => self.flags_cleared += 1,
            FlagChange::Expired => self.flags_expired += 1,
        }
    }
}

/// Await one per-session sweep step for at most `cfg.step_timeout` (#8335).
///
/// Why: one session's hung step must not use up the whole sweep's bound and
/// starve the sessions after it.
/// What: `None` on expiry, after logging the session id, name and step at
/// `error`. The bound fires at an await point — a held store lock, say. A step
/// blocked inside a tmux call is caught by the whole-sweep bound instead
/// ([`super::watchdog::DetachedSweep`]). A dropped `resume_auto` releases its
/// in-flight marker (an RAII guard), so the next sweep may retry.
/// Test: `a_hung_classify_step_is_abandoned_and_the_sweep_moves_on`.
async fn step_bounded<F: std::future::Future>(
    cfg: &SupervisorConfig,
    step: &str,
    record: &SessionRecord,
    fut: F,
) -> Option<F::Output> {
    let out = tokio::time::timeout(cfg.step_timeout, fut).await.ok();
    if out.is_none() {
        error!(
            id = %record.id,
            name = %record.tmux_name,
            step,
            limit_secs = cfg.step_timeout.as_secs(),
            "sweep step did not finish within its bound; abandoned it and \
             moved to the next session (#8335)"
        );
    }
    out
}

/// Settle an auto-resume that returned an error not already recorded.
///
/// Why (#8396): the sweep resumes what `mgr.list()` read as `Stopped`, but by
/// the time `resume_auto` reads the record another path may have made it
/// `Active`. The manager then refuses with "cannot resume a session in state
/// 'active'", and marking that refusal errored demoted a RUNNING session and
/// appended the message to its task every sweep — two to eight copies were
/// observed. A session that is already active is resume's goal reached.
/// What: when the error is [`ManagedError::InvalidState`] AND a fresh read
/// shows the record `Active`, logs and returns — no errored mark, no failure
/// counted. Every other error, including an `InvalidState` refusal for any
/// other state, keeps the #5208 handling: mark the record `Errored` so the
/// sweep stops retrying it, and count the failure.
/// Test: `an_already_active_session_is_not_marked_errored_by_a_stale_resume`,
/// `a_resume_refusal_for_a_non_active_state_is_still_recorded`,
/// `a_non_state_resume_error_is_still_recorded`.
pub(super) async fn settle_failed_resume(
    mgr: &Arc<SessionManager>,
    record: &SessionRecord,
    e: ManagedError,
    report: &mut TickReport,
) {
    // #8396: a stale `Stopped` read racing a resume that already succeeded.
    if matches!(e, ManagedError::InvalidState(..))
        && mgr
            .get(&record.id)
            .await
            .is_ok_and(|now| now.state == ManagedSessionState::Active)
    {
        info!(
            id = %record.id,
            name = %record.tmux_name,
            "auto-resume: session is already active; nothing to resume"
        );
        return;
    }
    error!(
        id = %record.id,
        name = %record.tmux_name,
        "auto-resume: failed: {e}"
    );
    // #5208: a failed auto-resume must not degrade to a log line while the
    // session stays dead and `Stopped`. Marking it `Errored` puts it in
    // `FleetMetrics.errored` — which drives the console's Degraded health — and
    // stops the sweep silently retrying the same doomed session every interval
    // forever. `resume` still accepts `Errored`, so a manual retry works.
    if let Err(mark_err) = mgr
        .mark_errored(&record.id, &format!("auto-resume failed: {e}"))
        .await
    {
        error!(
            id = %record.id,
            name = %record.tmux_name,
            "auto-resume: could not mark a failed resume as errored: {mark_err}"
        );
    }
    report.resume_failures += 1;
}

/// Read one active session's screen and bring its flag in line with it.
///
/// Why: the error paths must degrade without ending the sweep, and must never
/// clear a flag as if the prompt were gone (#14600). A blank capture counts as
/// a failed one.
/// What: captures the pane, runs [`classify_screen`] and hands the verdict to [`blocked_flag::apply`]. Returns the state and what
/// happened to the flag. `None` — flag and unknown count untouched, or a failed
/// write — when the capture fails, comes back blank, or the record cannot be
/// written; each is logged.
/// Test: `tick_classifies_active`,
/// `row_a_failed_capture_changes_neither_flag_nor_count`,
/// `a_blank_capture_changes_neither_flag_nor_count`,
/// `a_failed_decision_write_is_not_counted_and_is_retried`.
async fn classify_active(
    mgr: &Arc<SessionManager>,
    streaks: &UnknownStreaks,
    id: &crate::session_manager::ManagedSessionId,
    tmux_name: &str,
) -> Option<(ActivityState, FlagChange)> {
    let screen = match mgr.capture_pane(id, SCREEN_LINES).await {
        Ok(text) => text,
        Err(e) => {
            warn!(id = %id, name = %tmux_name, "supervisor: pane capture failed: {e}");
            return None;
        }
    };
    // #14600: a blank capture shows nothing, so it proves nothing.
    let Some(verdict) = classify_screen(&screen) else {
        warn!(id = %id, name = %tmux_name, "supervisor: pane capture is blank; screen not read");
        return None;
    };
    debug!(id = %id, name = %tmux_name, state = ?verdict.state, "supervisor: read session screen");
    let change = blocked_flag::apply(mgr, streaks, id, tmux_name, &verdict).await?;
    Some((verdict.state, change))
}
