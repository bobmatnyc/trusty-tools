//! `trusty-memory stop` against a daemon launchd supervises (#8750).
//!
//! Why: `stop` found its target only in the process table. A launchd-spawned
//! `serve --foreground` daemon that the scan did not classify — argv the table
//! could not read, or a unit between respawns — was reported as "No daemon
//! running" while launchd kept it alive. The supported way to stop a launchd
//! job is through its label.
//! What: [`stop_with_unit`] asks the `com.trusty.memory` unit for its pid
//! first. A running unit gets `launchctl kill SIGTERM gui/<uid>/<label>` and up
//! to the termination grace to drain. #12227: only when that pid is the one
//! bound to this env's socket; any other daemon, the unit's included, is left
//! running. The unit is never booted out: the plist's
//! `KeepAlive = { SuccessfulExit = false }` leaves a cleanly exited daemon
//! down, and the unit stays loaded for `service start` and the next login.
//! That keeps the per-crate stop policy #4113 and #4230 rely on; `service stop`
//! remains the command that unloads the unit. A loaded unit with no pid is
//! already current, so the install half of `service start` does nothing for
//! it; [`start_loaded_unit`] kickstarts it by label instead. The module is
//! compiled on macOS only; elsewhere `stop` is the process-table scan alone.
//! Test: `stop_terminates_a_launchd_daemon_the_process_table_misses`,
//! `stop_spares_a_launchd_daemon_that_does_not_own_the_socket`,
//! `stop_propagates_a_failed_launchd_kill`,
//! `stop_fails_when_the_launchd_daemon_outlives_the_grace`,
//! `stop_does_not_report_no_daemon_when_launchd_cannot_be_queried`,
//! `service_start_kickstarts_a_loaded_unit_with_no_pid`,
//! `launchctl_print_exits_classify_into_loaded_absent_or_error`.

use anyhow::{Context, Result, bail};
use colored::Colorize;
use std::time::{Duration, Instant};

use super::{ProcInfo, daemon_pids_in, pid_alive, stop_owner_in};
use std::path::Path;

/// launchd's view of the daemon's LaunchAgent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UnitState {
    /// No unit is loaded under the label.
    NotLoaded,
    /// The unit is loaded. `pid` is its running process; `None` between spawns.
    Loaded { pid: Option<u32> },
}

/// The route `stop` takes to launchd.
///
/// Why: the seam keeps every test away from the real user launchd domain —
/// a test must never signal the live installed daemon.
/// What: the unit's label, its state, and a SIGTERM delivered by label.
/// Test: `stop_terminates_a_launchd_daemon_the_process_table_misses`.
pub(crate) trait LaunchdUnit {
    /// The unit's launchd label.
    fn label(&self) -> &str;
    /// Whether the unit is loaded, and its pid.
    fn state(&self) -> Result<UnitState>;
    /// `launchctl kill SIGTERM` the unit's process, addressed by label.
    fn terminate(&self) -> Result<()>;
    /// `launchctl kickstart` the loaded unit: start it if it is not running.
    fn kickstart(&self) -> Result<()>;
}

/// What a `launchctl print` exit says about the unit (#8750).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PrintVerdict {
    /// Exit 0: the unit is loaded; its output names the pid, if any.
    Loaded,
    /// launchd's not-found answer: exit 113 or "Could not find service".
    NotLoaded,
}

/// Classify the exit of `launchctl print gui/<uid>/<label>`.
///
/// Why (#8750): every non-zero exit used to read as "not loaded", so a
/// launchctl that could not answer — permission, bad domain, a crash — let
/// `stop` fall through to "No daemon running" while launchd ran one.
/// What: `code` 0 is [`PrintVerdict::Loaded`]; 113, or stderr naming "Could not
/// find service", is [`PrintVerdict::NotLoaded`]; anything else, a signal death
/// (`None`) included, is an error carrying the code and stderr.
/// Test: `launchctl_print_exits_classify_into_loaded_absent_or_error`.
pub(crate) fn classify_print(code: Option<i32>, stderr: &str) -> Result<PrintVerdict> {
    /// launchctl's exit for a service the domain does not hold.
    const NOT_FOUND: i32 = 113;
    match code {
        Some(0) => Ok(PrintVerdict::Loaded),
        Some(NOT_FOUND) => Ok(PrintVerdict::NotLoaded),
        _ if stderr.contains("Could not find service") => Ok(PrintVerdict::NotLoaded),
        Some(c) => bail!("launchctl print exited {c}: {}", stderr.trim()),
        None => bail!("launchctl print died by signal: {}", stderr.trim()),
    }
}

/// The real `com.trusty.memory` LaunchAgent in the user's GUI domain.
pub(crate) struct UserLaunchAgent;

impl UserLaunchAgent {
    fn target(&self) -> String {
        format!(
            "gui/{}/{}",
            trusty_common::launchd::current_uid(),
            self.label()
        )
    }
}

impl LaunchdUnit for UserLaunchAgent {
    fn label(&self) -> &str {
        super::super::service::LAUNCHD_LABEL
    }

    fn state(&self) -> Result<UnitState> {
        let out = std::process::Command::new("launchctl")
            .arg("print")
            .arg(self.target())
            .output()
            .context("run launchctl print")?;
        // #8750: only launchd's not-found answer is "not loaded".
        let stderr = String::from_utf8_lossy(&out.stderr);
        if classify_print(out.status.code(), &stderr)? == PrintVerdict::NotLoaded {
            return Ok(UnitState::NotLoaded);
        }
        let printed = String::from_utf8_lossy(&out.stdout);
        Ok(UnitState::Loaded {
            pid: trusty_common::launchd_grace::parse_launchctl_pid(&printed),
        })
    }

    fn terminate(&self) -> Result<()> {
        let target = self.target();
        let out = std::process::Command::new("launchctl")
            .args(["kill", "SIGTERM"])
            .arg(&target)
            .output()
            .context("run launchctl kill")?;
        if !out.status.success() {
            bail!(
                "launchctl kill SIGTERM {target} exited {}: {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(())
    }

    fn kickstart(&self) -> Result<()> {
        let target = self.target();
        let out = std::process::Command::new("launchctl")
            .arg("kickstart")
            .arg(&target)
            .output()
            .context("run launchctl kickstart")?;
        if !out.status.success() {
            bail!(
                "launchctl kickstart {target} exited {}: {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(())
    }
}

/// Stop `owner`, the daemon bound to `socket`: by label when the unit runs it.
///
/// Why: see the module doc; #12227 for the socket scope.
/// What: when `unit` reports a live pid equal to `owner`, terminates it by
/// label and waits up to `unit_grace`. It is never SIGKILLed: a signal death
/// is a non-zero exit, which `KeepAlive` answers with a respawn. Otherwise
/// `owner` goes through [`stop_owner_in`] with `grace`, and a unit pid that is
/// not `owner` is never signalled. A unit whose state cannot be read is a
/// warning when `owner` is a table daemon, and the error otherwise.
///
/// # Errors
///
/// A failed `launchctl kill`, naming the label; a launchd daemon still alive
/// after `unit_grace`; an unreadable unit with an owner the table does not
/// show as a daemon; and every [`stop_owner_in`] error.
///
/// Test: `stop_terminates_a_launchd_daemon_the_process_table_misses`,
/// `stop_spares_a_launchd_daemon_that_does_not_own_the_socket`,
/// `stop_propagates_a_failed_launchd_kill`,
/// `stop_fails_when_the_launchd_daemon_outlives_the_grace`,
/// `stop_does_not_report_no_daemon_when_launchd_cannot_be_queried`.
pub(crate) fn stop_with_unit(
    procs: &[ProcInfo],
    me: u32,
    socket: &Path,
    owner: u32,
    grace: Duration,
    unit: &dyn LaunchdUnit,
    unit_grace: Duration,
) -> Result<()> {
    let label = unit.label().to_string();
    let unit_pid = match unit.state() {
        Ok(UnitState::Loaded { pid }) => pid.filter(|p| *p != me && pid_alive(*p)),
        Ok(UnitState::NotLoaded) => None,
        Err(e) => {
            // #8750: unknown is not "nothing running" — keep the error.
            if !daemon_pids_in(procs, me).contains(&owner) {
                return Err(e.context(format!(
                    "could not query launchd unit {label}, and pid {owner} on {} is not \
                     a trusty-memory daemon in the process table",
                    socket.display()
                )));
            }
            eprintln!(
                "{} could not query launchd unit {label}: {e:#}",
                "⚠".yellow()
            );
            None
        }
    };
    // #12227: the unit is stopped by label only when it runs the socket owner.
    let pid = match unit_pid {
        Some(pid) if pid == owner => pid,
        Some(pid) => {
            eprintln!(
                "{} launchd unit {label} runs pid {pid}, but {} is served by pid {owner}; \
                 stopping only pid {owner} (#12227)",
                "⚠".yellow(),
                socket.display()
            );
            return stop_owner_in(socket, owner, procs, me, grace);
        }
        None => return stop_owner_in(socket, owner, procs, me, grace),
    };
    println!(
        "{} Stopping launchd unit {label} (pid {pid}; up to {}s to drain)…",
        "⟳".cyan(),
        unit_grace.as_secs()
    );
    unit.terminate()
        .with_context(|| format!("stop launchd unit {label} (#8750)"))?;
    if !wait_for_exit(pid, unit_grace) {
        bail!(
            "launchd unit {label}: daemon pid {pid} still running {}s after SIGTERM",
            unit_grace.as_secs()
        );
    }
    println!("{} {}", "✓".green(), stopped_message(&label));
    Ok(())
}

/// What `stop` tells the operator once the launchd daemon is down.
///
/// Why (#8750): the unit stays loaded with no pid, so the install half of
/// `service start` finds it current and does nothing; only the kickstart in
/// [`start_loaded_unit`] brings the daemon back. The message names the command
/// that does that.
/// Test: `stop_message_names_the_command_that_restarts_the_daemon`.
pub(crate) fn stopped_message(label: &str) -> String {
    format!(
        "Daemon stopped; {label} stays loaded with no process. Bring it back with \
         `trusty-memory service start` (it kickstarts the loaded unit)."
    )
}

/// What [`start_loaded_unit`] found or did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StartOutcome {
    /// The unit already ran this pid; nothing was done.
    AlreadyRunning(u32),
    /// The unit had no process; a kickstart started this pid.
    Kickstarted(u32),
}

/// Make sure the loaded unit has a running daemon (#8750).
///
/// Why: after a clean exit (`stop`, or the single-instance guard) the unit is
/// loaded with no pid. `KeepAlive::OnSuccess` does not respawn it, and the
/// install half of `service start` sees an unchanged unit and returns
/// `AlreadyCurrent`, so `service start` left the daemon down.
/// What: a running unit is left alone. A loaded unit with no pid is
/// kickstarted by label, then polled for up to `wait` until launchd reports a
/// pid.
///
/// # Errors
///
/// A unit that is not loaded, an unreadable state, a failed kickstart, and a
/// kickstarted unit that still has no pid after `wait`.
///
/// Test: `service_start_kickstarts_a_loaded_unit_with_no_pid`,
/// `service_start_leaves_a_running_unit_alone`,
/// `service_start_fails_when_the_kickstarted_unit_never_runs`.
pub(crate) fn start_loaded_unit(unit: &dyn LaunchdUnit, wait: Duration) -> Result<StartOutcome> {
    let label = unit.label().to_string();
    match unit.state()? {
        UnitState::NotLoaded => bail!("launchd unit {label} is not loaded"),
        UnitState::Loaded { pid: Some(pid) } => return Ok(StartOutcome::AlreadyRunning(pid)),
        UnitState::Loaded { pid: None } => {}
    }
    unit.kickstart()
        .with_context(|| format!("kickstart launchd unit {label} (#8750)"))?;
    let deadline = Instant::now() + wait;
    loop {
        if let UnitState::Loaded { pid: Some(pid) } = unit.state()? {
            return Ok(StartOutcome::Kickstarted(pid));
        }
        if Instant::now() >= deadline {
            bail!(
                "kickstarted launchd unit {label}, but it has no process after {}s — \
                 see `trusty-memory service logs`",
                wait.as_secs()
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Poll until `pid` is gone, or `grace` runs out. True when it exited.
fn wait_for_exit(pid: u32, grace: Duration) -> bool {
    let deadline = Instant::now() + grace;
    loop {
        if !pid_alive(pid) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}
