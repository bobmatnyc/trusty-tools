//! `tm sessions resume --all [--dry-run]` (#10329).
//!
//! Why: after a reboot tmux is gone and every managed session reads `stopped`;
//! resuming them one name at a time is the only path without this verb.
//! What: [`session_resume_all`] lists the managed sessions, classifies each
//! with [`select`] from the daemon's own `state`, resumes the selected ones in
//! turn through the one-session verb's daemon-side half, prints one line per
//! session naming its prior state, and fails when any row failed
//! ([`verdict`]).
//! Test: the `#[cfg(test)]` suite in `resume_all_tests.rs`.

use trusty_mpm::client::{DaemonClient, ManagedSessionSummary};
use trusty_mpm::session_manager::ManagedSessionState;

use super::guided_resume::{DaemonResume, resume_on_daemon};

/// What `--all` does with one listed session.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Selection {
    /// Stopped or errored: resume it.
    Resume,
    /// Leave it alone by design; the reason is printed.
    Skip(String),
    /// It cannot be resumed; the reason is printed and the run fails.
    Fail(String),
}

/// One session's result, as printed.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// The daemon restarted its runtime.
    Resumed,
    /// `--dry-run`: it would be resumed.
    WouldResume,
    /// Not resumed, by design.
    Skipped(String),
    /// Not resumed, and the run fails: the resume failed or cannot be tried.
    Failed(String),
}

/// One printed row: the session name, the state it was listed in, and its
/// outcome.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Row {
    pub(crate) name: String,
    pub(crate) prior: String,
    pub(crate) outcome: Outcome,
}

/// Classify one session for `--all`, from the daemon's own state.
///
/// Why: #10329 — the daemon reconciles `state` against live tmux for display
/// (#3302), so it already says which sessions are stopped and which are live;
/// this reads that verdict and never probes tmux itself.
/// What: `None` for a tombstone (`deleted`, or a terminal state) — it is not
/// listed at all. A state the daemon does not define is
/// [`Selection::Fail`] (`unknown state <X>`). `active`/`provisioning` are
/// skipped as `live`. A `stopped`/`errored` session is
/// [`Selection::Resume`], except an Architect row (the daemon refuses it,
/// #8942), which is skipped, and an `unresumable` one (its workspace is gone,
/// #2595), which fails.
/// Test: `select_resumes_stopped_and_errored_and_skips_live`,
/// `select_skips_architect_and_fails_unresumable_and_unknown`,
/// `select_omits_tombstones`.
pub(crate) fn select(session: &ManagedSessionSummary) -> Option<Selection> {
    let terminal =
        |wire: &str| ManagedSessionState::from_wire(wire).is_some_and(|s| s.is_terminal());
    let persisted = session.persisted_state.as_deref().unwrap_or(&session.state);
    if session.deleted || terminal(&session.state) || terminal(persisted) {
        return None;
    }
    // #10329 (ar-A00): an unknown state fails; nothing is resumed for it.
    let Some(state) = ManagedSessionState::from_wire(&session.state) else {
        return Some(Selection::Fail(format!("unknown state {}", session.state)));
    };
    if matches!(
        state,
        ManagedSessionState::Active | ManagedSessionState::Provisioning
    ) {
        return Some(Selection::Skip("live".to_owned()));
    }
    if crate::commands::session_tui::state::is_architect_row(session) {
        return Some(Selection::Skip(
            "Architect session; `tm fleet relaunch` restarts it".to_owned(),
        ));
    }
    // #10329 (ar-A00): a resume that cannot succeed is a failure, not a skip.
    if session.unresumable {
        return Some(Selection::Fail("workspace gone".to_owned()));
    }
    Some(Selection::Resume)
}

/// The one resume step `--all` performs per selected session.
///
/// Why: a seam, so the selection and aggregation run in tests with no daemon.
/// What: resumes `session` daemon-side and reports what the daemon did.
/// Test: `FakeResumer` in `resume_all_tests.rs`.
pub(crate) trait Resumer {
    /// Resume one session; `Err` carries the reason it failed.
    async fn resume(&mut self, session: &ManagedSessionSummary) -> anyhow::Result<DaemonResume>;
}

/// The production [`Resumer`]: the one-session verb's daemon-side half.
struct DaemonResumer<'a>(&'a DaemonClient);

impl Resumer for DaemonResumer<'_> {
    async fn resume(&mut self, session: &ManagedSessionSummary) -> anyhow::Result<DaemonResume> {
        resume_on_daemon(self.0, session).await
    }
}

/// Resume every selected session in turn and collect one row per listed one.
///
/// Why: #10329 — one failure must not stop the rest, and `--dry-run` must
/// send nothing.
/// What: walks `sessions` in order; omits a session [`select`] drops, records
/// a skip or a failure as is, and for a selected session records
/// [`Outcome::WouldResume`] under `dry_run` (no call) or calls `resumer` and
/// maps its result. A runtime found already live reads as skipped `live`, a
/// tombstone as skipped `decommissioned`; a failure's whole error chain
/// becomes the one-line reason. Each row carries the listed state.
/// Test: `run_dry_run_issues_no_resume`,
/// `run_continues_past_a_failed_session`,
/// `run_reports_live_and_terminal_results_as_skipped`,
/// `run_fails_an_unresumable_session_without_resuming_it`,
/// `run_fails_an_unknown_state_without_resuming_it`.
pub(crate) async fn run(
    sessions: &[ManagedSessionSummary],
    dry_run: bool,
    resumer: &mut impl Resumer,
) -> Vec<Row> {
    let mut rows = Vec::new();
    for session in sessions {
        let outcome = match select(session) {
            None => continue,
            Some(Selection::Skip(reason)) => Outcome::Skipped(reason),
            Some(Selection::Fail(reason)) => Outcome::Failed(reason),
            Some(Selection::Resume) if dry_run => Outcome::WouldResume,
            Some(Selection::Resume) => match resumer.resume(session).await {
                Ok(DaemonResume::Restarted(_)) => Outcome::Resumed,
                Ok(DaemonResume::Live) => Outcome::Skipped("live".to_owned()),
                Ok(DaemonResume::Terminal) => Outcome::Skipped("decommissioned".to_owned()),
                Err(e) => Outcome::Failed(format!("{e:#}").replace('\n', " ")),
            },
        };
        rows.push(Row {
            name: session.name.clone(),
            prior: session.state.clone(),
            outcome,
        });
    }
    rows
}

/// The line printed for one row.
///
/// What: `resumed <name> (was <state>)`, `would resume <name> (was <state>)`,
/// `failed <name> (was <state>): <reason>`, or
/// `skipped <name>: <reason> (<state>)`.
/// Test: `render_names_each_outcome`.
pub(crate) fn render(row: &Row) -> String {
    let (name, prior) = (&row.name, &row.prior);
    match &row.outcome {
        Outcome::Resumed => format!("resumed {name} (was {prior})"),
        Outcome::WouldResume => format!("would resume {name} (was {prior})"),
        Outcome::Skipped(reason) => format!("skipped {name}: {reason} ({prior})"),
        Outcome::Failed(reason) => format!("failed {name} (was {prior}): {reason}"),
    }
}

/// The exit verdict: `Err` when any row failed, `Ok` otherwise.
///
/// Test: `verdict_fails_only_when_a_row_failed`.
pub(crate) fn verdict(rows: &[Row]) -> anyhow::Result<()> {
    let failed = rows
        .iter()
        .filter(|r| matches!(r.outcome, Outcome::Failed(_)))
        .count();
    if failed > 0 {
        anyhow::bail!("{failed} session(s) failed to resume");
    }
    Ok(())
}

/// Run `tm sessions resume --all [--dry-run]`.
///
/// Why: see the module doc.
/// What: GETs the managed list, [`run`]s it against the daemon, prints one
/// [`render`]ed line per row (or `no managed sessions to resume` for an empty
/// set), and returns [`verdict`]. A list failure is the command's error.
/// Test: the pure seams it composes — `run_*`, `render_*`, `verdict_*`.
pub(crate) async fn session_resume_all(daemon: &DaemonClient, dry_run: bool) -> anyhow::Result<()> {
    // #10329: the daemon's list is the only source of stopped/live.
    let sessions = daemon.list_managed_sessions().await?;
    let rows = run(&sessions, dry_run, &mut DaemonResumer(daemon)).await;
    if rows.is_empty() {
        println!("no managed sessions to resume");
    }
    for row in &rows {
        println!("{}", render(row));
    }
    verdict(&rows)
}

#[cfg(test)]
#[path = "resume_all_tests.rs"]
mod tests;
