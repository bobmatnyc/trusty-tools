//! Which process the post-send launch check looks for, by runtime (#13833).
//!
//! Why: [`super::launch_verify::verify_launch`] polls
//! `ManagedTmuxDriver::runtime_ready`, which the real driver answers with a
//! `claude` probe. A `tcode` pane never runs `claude`, so every live plain
//! `tcode` launch was marked errored.
//! What: [`probe_launch`] keeps the `claude` probe for Claude Code and polls
//! `ManagedTmuxDriver::harness_ready` with `tcode` for every other runtime.
//! A `tcode` run that finished before the probe saw it, and reported
//! `Completed` through `tm __run-finished`, counts as a launch that came up.
//! Test: `a_live_plain_tcode_pane_is_not_failed_for_a_missing_claude_process`
//! in `launch_verify.rs`.

use std::time::Duration;

use super::launch_verify::{LaunchOutcome, verify_launch};
use crate::runtime::RuntimeKind;
use crate::session_manager::{ManagedTmuxDriver, SessionManager, SessionRecord, StopCause};

/// The process a launch of `kind` runs in its pane.
///
/// What: `claude` for Claude Code; `tcode` for every other runtime, all of
/// which launch the `tcode` binary (the micro mode adds a flag, not a binary).
/// Test: `a_live_plain_tcode_pane_is_not_failed_for_a_missing_claude_process`.
pub(crate) fn runtime_process(kind: RuntimeKind) -> &'static str {
    if kind == RuntimeKind::ClaudeCode {
        "claude"
    } else {
        "tcode"
    }
}

/// Poll `record`'s pane for the runtime it names.
///
/// Why: see the module doc.
/// What: Claude Code goes through [`verify_launch`] unchanged. Any other
/// runtime polls [`ManagedTmuxDriver::harness_ready`] on the same budget and
/// with the same `Unverifiable` rule; a `NotStarted` verdict on a record that
/// the store already marks [`StopCause::Completed`] becomes `Running`, because
/// that run came up and finished inside the budget.
/// Test: `a_live_plain_tcode_pane_is_not_failed_for_a_missing_claude_process`.
pub(crate) async fn probe_launch(
    mgr: &SessionManager,
    tmux: &dyn ManagedTmuxDriver,
    record: &SessionRecord,
    attempts: u32,
    interval: Duration,
) -> LaunchOutcome {
    let name = record.tmux_name.as_str();
    if record.runtime == RuntimeKind::ClaudeCode {
        return verify_launch(tmux, name, attempts, interval).await;
    }
    let harness = runtime_process(record.runtime);
    let ready = || tmux.harness_ready(name, harness);
    let outcome = poll_launch(tmux, name, attempts, interval, ready).await;
    if outcome == LaunchOutcome::NotStarted && finished_cleanly(mgr, record).await {
        return LaunchOutcome::Running;
    }
    outcome
}

/// Whether the store marks `record`'s run as finished with status 0.
///
/// What: a read failure is "no", so the launch keeps its failure verdict.
async fn finished_cleanly(mgr: &SessionManager, record: &SessionRecord) -> bool {
    mgr.get(&record.id)
        .await
        .is_ok_and(|stored| stored.stop_cause == Some(StopCause::Completed))
}

/// [`verify_launch`]'s loop, with `ready` as the probe (#13833).
///
/// What: `Unverifiable` at once when `tmux` cannot see the session, else up
/// to `attempts` calls of `ready`, `interval` apart.
/// Test: the `verify_launch_*` tests in `launch_verify.rs`.
pub(crate) async fn poll_launch(
    tmux: &dyn ManagedTmuxDriver,
    tmux_name: &str,
    attempts: u32,
    interval: Duration,
    ready: impl Fn() -> bool,
) -> LaunchOutcome {
    // Ask observability BEFORE spending any of the budget: a driver that cannot
    // see the session can only ever answer `false`, and 4.5 s of polling to
    // learn nothing would tax every hermetic test on this path.
    if !tmux.session_exists(tmux_name) {
        return LaunchOutcome::Unverifiable;
    }
    for attempt in 0..attempts.max(1) {
        if attempt > 0 {
            tokio::time::sleep(interval).await;
        }
        if ready() {
            return LaunchOutcome::Running;
        }
    }
    LaunchOutcome::NotStarted
}
