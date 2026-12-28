//! The daemon restarts a lost Architect through `tm fleet relaunch` (#14511).
//!
//! Why: the daemon's auto-resume switch covers the
//! Architect too. Its launch needs the binding, the lockdown and the poller
//! that only the fleet path sets up, so the daemon runs that command and never
//! resumes the record itself.
//! What: [`ArchitectRestart::tick`] runs on every auto-resume tick. With the
//! switch on it makes one attempt per lost tmux server, on record before the
//! launch starts, and shows a failure on the Architect's record. An Architect
//! that still runs ends the attempt.
//! Test: `tests/tm_fleet_architect_restart_14511.rs`.

use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use tracing::{info, warn};

use crate::core::architect_launch::live_architect_lineage;
use crate::daemon::DaemonState;
use crate::session_manager::SessionManager;
use crate::session_manager::architect_restart::LostArchitect;

/// How long one launch may take before it counts as failed. It is not killed.
const LAUNCH_BUDGET: Duration = Duration::from_secs(300);

/// The longest failure text kept on the record, in characters.
const WHY_MAX: usize = 600;

/// The launch's output, in the session manager's data directory.
const LOG_FILE: &str = "architect-restart.log";

/// How `main` starts the error it prints.
const ERROR_MARK: &str = "Error: ";

/// How `failed_verdict` starts the error of a run that started and bound the
/// Architect, but had a later step fail.
const PARTIAL_MARK: &str = "tm fleet relaunch failed: ";

/// The Architect half of the auto-resume loop (#14511).
pub(super) struct ArchitectRestart {
    state: Arc<DaemonState>,
    /// Whether the last tick already found an Architect that still ran.
    survivor_seen: bool,
}

impl ArchitectRestart {
    pub(super) fn new(state: Arc<DaemonState>) -> Self {
        Self {
            state,
            survivor_seen: false,
        }
    }

    /// Note a person's stop, then restart a lost Architect when `on`.
    ///
    /// What: in order, each a reason to launch nothing: the first run cannot be
    /// recorded; the switch is off; no Architect is lost; this server's attempt
    /// is on record or that record does not read; tmux is refused here; an
    /// Architect `claude` still runs; the session name is live. The first sight of a survivor waits one tick,
    /// because a `claude` can outlive its server by a moment; the second ends
    /// the attempt. An attempt the daemon did not live to settle is reported
    /// as failed, or only closed when no Architect is lost.
    /// Test: `a_stop_from_before_the_first_run_is_not_undone_14511`,
    /// `the_auto_resume_switch_decides_the_architect_restart_14511`,
    /// `a_surviving_architect_stops_the_automatic_restart_14511`,
    /// `a_tick_closes_an_attempt_whose_architect_runs_14511`,
    /// `a_failed_architect_restart_is_not_repeated_after_a_daemon_restart_14511`.
    pub(super) async fn tick(&mut self, on: bool) {
        let mgr = self.state.session_manager().await;
        mgr.note_architect_stops().await;
        // Before the switch is read: it must not revive an old stop later.
        if let Err(why) = mgr.begin_restart_attempts().await {
            warn!(
                "the Architect is not restarted, the first run cannot be recorded: {why} (#14511)"
            );
            return;
        }
        let lost = mgr.lost_architect().await;
        if lost.is_none() {
            close_orphaned_attempt(&mgr).await;
        }
        if !on {
            return;
        }
        let Some(lost) = lost else {
            self.survivor_seen = false;
            return;
        };
        match mgr.restart_attempt() {
            Ok(Some(attempt)) if attempt.server == lost.server => {
                if !attempt.settled {
                    let why = "the daemon stopped before the launch ended".to_owned();
                    settle(&mgr, &lost, Err(why)).await;
                }
                return;
            }
            Ok(_) => {}
            Err(why) => {
                warn!(
                    "the Architect is not restarted, its last attempt is unknown: {why} (#14511)"
                );
                return;
            }
        }
        let root = self.state.framework_root().to_path_buf();
        if let Some(why) = crate::core::tmux_access::tmux_access_for_root(&root).skip_reason() {
            warn!("the Architect is not restarted: {why} (#14511)");
            return;
        }
        let survivor = tokio::task::spawn_blocking(move || survivor(&root))
            .await
            .unwrap_or_else(|e| Some(format!("the launch records could not be read: {e}")));
        if survivor.is_some() && !std::mem::replace(&mut self.survivor_seen, true) {
            return;
        }
        self.survivor_seen = false;
        // The tmux name must be free, also of the dead session's legacy row,
        // or `tm fleet relaunch` is refused it. A live name is a person's
        // session, so nothing is attempted.
        if survivor.is_none()
            && let Err(e) = self
                .state
                .settle_dead_managed_session(&lost.record.id)
                .await
        {
            info!("the Architect is not restarted yet: {e} (#14511)");
            return;
        }
        // On record first: an attempt that cannot be remembered could loop.
        if let Err(why) = mgr.record_restart_attempt(&lost.server, false) {
            warn!("the Architect is not restarted, the attempt cannot be recorded: {why} (#14511)");
            return;
        }
        let outcome = match survivor {
            Some(why) => Err(why),
            None => launch(&mgr, &lost).await,
        };
        settle(&mgr, &lost, outcome).await;
    }
}

/// Close an attempt that an earlier daemon left open, with no Architect lost.
///
/// Why: the launch can outlive the daemon that started it. The next boot then
/// finds the Architect's session live, so no lost record ever settles the
/// attempt. While it is open no rebind moves the record off the dead server,
/// and the next loss would read as this attempt's.
/// What: marks it settled, then rebinds. This daemon's own launch is never
/// closed here: a tick awaits its launch and settles it before it returns,
/// and the one loop runs one tick at a time.
/// Test: `a_tick_closes_an_attempt_whose_architect_runs_14511`.
async fn close_orphaned_attempt(mgr: &SessionManager) {
    let Ok(Some(attempt)) = mgr.restart_attempt() else {
        return;
    };
    if attempt.settled {
        return;
    }
    if let Err(why) = mgr.record_restart_attempt(&attempt.server, true) {
        warn!("the Architect's open restart attempt could not be closed: {why} (#14511)");
        return;
    }
    info!(server = %attempt.server, "closed a restart attempt of an earlier daemon; no Architect is lost (#14511)");
    mgr.rebind_stale_panes().await;
}

/// Why an Architect `claude` may still run, on any tmux server; `None` when
/// no launch record names a live one.
fn survivor(root: &Path) -> Option<String> {
    match live_architect_lineage(root) {
        Ok(pids) => pids
            .first()
            .map(|pid| format!("an Architect `claude` (pid {pid}) still runs")),
        Err(why) => Some(format!("the launch records could not be read: {why}")),
    }
}

/// The launch's `PATH`: the daemon's own, then where an operator's tools are.
///
/// Why: launchd's short `PATH` has neither `claude` nor `tmux`. The launch
/// reads the version of a bare `claude`, and the poller's script runs a bare
/// `tmux`. Ordinary resume finds both through `resolve_binary` (#1298).
/// What: `inherited`, then [`daemon_path_dirs`] with those under `home`
/// first, as in a login shell. An entry that cannot be joined gives `Err`.
/// Test: `a_daemon_on_the_launchd_path_restarts_the_architect_14511`,
/// `the_launch_path_adds_the_operators_dirs_14511`.
///
/// [`daemon_path_dirs`]: trusty_common::bin_resolve::daemon_path_dirs
fn launch_path(inherited: &OsStr, home: Option<&Path>) -> Result<OsString, String> {
    let mut tools = trusty_common::bin_resolve::daemon_path_dirs();
    tools.sort_by_key(|dir| !home.is_some_and(|home| dir.starts_with(home)));
    let inherited = std::env::split_paths(inherited).filter(|dir| dir.is_absolute());
    std::env::join_paths(inherited.chain(tools)).map_err(|e| format!("no PATH for the launch: {e}"))
}

/// Run `tm fleet relaunch --after-server-loss` for `lost`.
async fn launch(mgr: &SessionManager, lost: &LostArchitect) -> Result<(), String> {
    let record = &lost.record;
    info!(name = %record.tmux_name, server = %lost.server, "the Architect's tmux server is gone; relaunching it (#14511)");
    let exe = std::env::current_exe().map_err(|e| format!("no path to tm: {e}"))?;
    let inherited = std::env::var_os("PATH").unwrap_or_default();
    let path = launch_path(&inherited, dirs::home_dir().as_deref())?;
    let log = mgr.data_dir().join(LOG_FILE);
    let no_log = |e: std::io::Error| format!("{}: {e}", log.display());
    let out = std::fs::File::create(&log).map_err(no_log)?;
    let err = out.try_clone().map_err(no_log)?;
    let mut child = tokio::process::Command::new(exe)
        .args(["fleet", "relaunch", "--after-server-loss", "--dir"])
        .arg(&record.cwd)
        .args(["--session", &record.tmux_name])
        .env("PATH", path)
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        // A daemon that stops does not take the launch with it.
        .process_group(0)
        .spawn()
        .map_err(|e| format!("tm could not be started: {e}"))?;
    match tokio::time::timeout(LAUNCH_BUDGET, child.wait()).await {
        Ok(Ok(status)) if status.success() => Ok(()),
        Ok(Ok(_)) => Err(why_failed(
            &std::fs::read_to_string(&log).unwrap_or_default(),
        )),
        Ok(Err(e)) => Err(format!("the launch could not be awaited: {e}")),
        Err(_) => Err(format!(
            "the launch did not end within {} s",
            LAUNCH_BUDGET.as_secs()
        )),
    }
}

/// The command's own error from its output, on one line and bounded.
///
/// What: a [`PARTIAL_MARK`] error first, because the step it names can quote
/// an `Error: ` of the poller's script.
/// Test: `the_failure_text_is_the_commands_own_error_14511`.
fn why_failed(log: &str) -> String {
    let partial = format!("{ERROR_MARK}{PARTIAL_MARK}");
    let at = log.rfind(&partial).or_else(|| log.rfind(ERROR_MARK));
    let error = at.map_or(log, |at| &log[at + ERROR_MARK.len()..]);
    let line = error.split_whitespace().collect::<Vec<_>>().join(" ");
    line.chars().take(WHY_MAX).collect()
}

/// Close the attempt, and show a failure on the record and in the log.
///
/// What: closing the attempt lets a rebind move the record again, so a session
/// the launch left running is bound first and is never called failed. When
/// only a step after the Architect's start failed, its record says so and
/// stays `Active`. Any other failure goes on the stopped record, or on the
/// `Active` one when its session still runs.
/// Test: `a_poller_that_stays_down_is_shown_beside_a_running_architect_14511`,
/// `a_failed_restart_is_shown_on_an_active_architect_14511`,
/// `a_failed_architect_restart_keeps_the_conversation_14511`.
async fn settle(mgr: &SessionManager, lost: &LostArchitect, outcome: Result<(), String>) {
    if let Err(why) = mgr.record_restart_attempt(&lost.server, true) {
        warn!("the Architect's restart attempt could not be closed: {why} (#14511)");
    }
    let Err(why) = outcome else {
        info!(name = %lost.record.tmux_name, "the Architect runs again (#14511)");
        return;
    };
    // The failed launch has already killed its session, unless that one runs.
    mgr.rebind_stale_panes().await;
    let name = &lost.record.tmux_name;
    let log = mgr.data_dir().join(LOG_FILE);
    if let Some(why) = why.strip_prefix(PARTIAL_MARK) {
        let note = format!(
            "the Architect runs after an automatic restart, but a step failed: {why}; fix it and \
             run `tm fleet init`"
        );
        if mgr.note_partial_restart(lost, &note).await {
            warn!(name = %name, log = %log.display(), "{note} (#14511)");
            return;
        }
    }
    let note = format!(
        "automatic restart after the loss of its tmux server failed: {why}; start it with `tm \
         fleet relaunch`"
    );
    warn!(name = %name, log = %log.display(), "the Architect: {note} (#14511)");
    if mgr.note_restart_failure(lost, &note).await {
        return;
    }
    let note = format!(
        "the Architect's tmux session runs, but its automatic restart failed: {why}; check it and \
         run `tm fleet init`"
    );
    mgr.note_partial_restart(lost, &note).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #14511: the inherited `PATH` stays first, and the operator's own
    /// directories come before Homebrew's.
    #[test]
    fn the_launch_path_adds_the_operators_dirs_14511() {
        let home = dirs::home_dir().expect("home");
        let path = launch_path(OsStr::new("/usr/bin:rel:/bin"), Some(&home)).expect("a PATH");
        let dirs: Vec<_> = std::env::split_paths(&path).collect();
        let at = |dir: &Path| dirs.iter().position(|d| d == dir);
        assert_eq!(dirs[..2], [Path::new("/usr/bin"), Path::new("/bin")]);
        assert_eq!(at(&home.join(".local/bin")), Some(2), "{dirs:?}");
        assert!(at(Path::new("/opt/homebrew/bin")) > Some(2), "{dirs:?}");
    }

    /// #14511: the reason shown is the last `Error:` block, not the steps
    /// before it, and it is bounded.
    #[test]
    fn the_failure_text_is_the_commands_own_error_14511() {
        let log = "ok step\nError: not started\n\nCaused by:\n    no claude\n";
        assert_eq!(why_failed(log), "not started Caused by: no claude");
        assert_eq!(why_failed("no marker"), "no marker");
        let partial = "tm fleet relaunch failed: poller start: OSError: no tmux";
        assert_eq!(why_failed(&format!("ok\nError: {partial}\n")), partial);
        let long = format!("Error: {}", "x".repeat(2 * WHY_MAX));
        assert_eq!(why_failed(&long).chars().count(), WHY_MAX);
    }
}
