//! Handler for `trusty-memory stop` — terminates the running daemon.
//!
//! Why: with `start` now self-spawning a background daemon, operators need a
//! matching `stop` that does not depend on launchd / systemd. The historical
//! `service stop` only worked on macOS launchd-managed installations; a
//! `start`-spawned daemon is just a detached child process whose only public
//! handle is its name on the process table and its address file at
//! `~/.trusty-memory/http_addr`.
//! What: resolves this env's daemon socket and asks the kernel which pid
//! listens on it (#12227); that pid, when the process table shows it as a
//! daemon-mode `trusty-memory serve` (not a stdio bridge, not `cargo run`), is
//! the only one signalled: SIGTERM, up to five seconds to exit, then SIGKILL.
//! Nothing bound is an error naming the socket. On macOS, when the
//! `com.trusty.memory` unit runs that same pid it is stopped through its label
//! (`launchd::stop_with_unit`, #8750).
//! Test: `daemon_pids_in_returns_only_daemon_mode_serve_processes`,
//! `find_daemon_pids_finds_a_live_serve_foreground_process`,
//! `stop_terminates_the_daemon_and_spares_a_stdio_bridge`.

use anyhow::{Result, bail};
use colored::Colorize;
use std::time::{Duration, Instant};

/// How long `stop` waits after SIGTERM before sending SIGKILL.
const TERM_GRACE: Duration = Duration::from_secs(5);

/// Stop the `trusty-memory` daemon bound to this env's socket.
///
/// Why: #12227 — the daemon serving this env's socket is the one this env
/// owns; a process-name scan also stopped daemons of other data dirs. Exits
/// non-zero, naming the socket, when nothing is bound there, and non-zero when
/// the daemon is still alive after SIGKILL.
/// What: `sandbox::StopTarget::resolve` reads the socket's peer pid (the live
/// socket, or the `TRUSTY_DATA_DIR_OVERRIDE` one, #9140). Live: on macOS,
/// `launchd::stop_with_unit` for that pid and the real `com.trusty.memory`
/// unit (#8750); elsewhere, [`stop_owner_in`]. Override: [`stop_owner_in`]
/// only. On a clean stop, removes the stale address file.
/// Test: `live_stop_signals_only_the_daemon_bound_to_the_env_socket`,
/// `live_stop_with_nothing_bound_names_the_socket_and_signals_nothing`,
/// `stop_terminates_a_launchd_daemon_the_process_table_misses`,
/// `stop_terminates_the_daemon_and_spares_a_stdio_bridge`,
/// `stop_reports_no_daemon_when_only_bridges_run`,
/// `stop_fails_when_a_daemon_is_still_alive_after_sigkill`,
/// `stop_under_a_data_dir_override_never_reaches_the_live_unit`.
pub async fn handle_stop() -> Result<()> {
    // #9140: an override stops only its own daemon, never the live unit.
    let target = sandbox::StopTarget::resolve().await?;
    let procs = list_processes();
    let me = std::process::id();
    sandbox::stop_target(&target, &procs, me, TERM_GRACE, |socket, owner| {
        stop_live(&procs, me, socket, owner)
    })?;
    cleanup_addr_file();
    Ok(())
}

/// Stop the live install's socket owner `owner`: through the launchd unit
/// when it runs that pid (macOS, #8750), else by pid (#12227).
fn stop_live(procs: &[ProcInfo], me: u32, socket: &std::path::Path, owner: u32) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        launchd::stop_with_unit(
            procs,
            me,
            socket,
            owner,
            TERM_GRACE,
            &launchd::UserLaunchAgent,
            trusty_common::shutdown::termination_grace(),
        )
    }
    #[cfg(not(target_os = "macos"))]
    {
        stop_owner_in(socket, owner, procs, me, TERM_GRACE)
    }
}

/// Stop `owner`, the pid serving `socket`, and no other process.
///
/// Why: #12227 — the socket owner is the one daemon this env may stop. The
/// table check (#9140) refuses a listener that is not a daemon-mode
/// `trusty-memory`, so a bridge or a foreign process is never signalled.
/// What: refuses unless `owner` is in [`daemon_pids_in`]`(procs, me)`, then
/// runs [`stop_daemons_in`] over that one row.
///
/// # Errors
///
/// An owner that is `me` or not a `trusty-memory` daemon in `procs`, naming
/// `socket`; every [`stop_daemons_in`] error.
///
/// Test: `live_stop_signals_only_the_daemon_bound_to_the_env_socket`,
/// `sandbox_stop_signals_only_the_socket_owner`,
/// `sandbox_stop_without_proof_of_ownership_fails_and_signals_nothing`.
pub(crate) fn stop_owner_in(
    socket: &std::path::Path,
    owner: u32,
    procs: &[ProcInfo],
    me: u32,
    grace: Duration,
) -> Result<()> {
    if !daemon_pids_in(procs, me).contains(&owner) {
        bail!(
            "pid {owner} serves {} but is not a trusty-memory daemon in the process table; \
             refusing to signal it (#9140)",
            socket.display()
        );
    }
    let owned: Vec<ProcInfo> = procs.iter().filter(|p| p.pid == owner).cloned().collect();
    stop_daemons_in(&owned, me, grace)
}

/// Signal the daemons in `procs` (excluding `me`) until they exit.
///
/// Why (#277): the targets are [`daemon_pids_in`]'s, so the stdio bridge each
/// MCP client session runs is never signalled; killing one strands its
/// session without memory tools. Split from [`handle_stop`] so a test can
/// hand in a process table that holds only its own stand-ins.
/// What: SIGTERM phase, poll up to `grace` for exit, SIGKILL phase.
///
/// # Errors
///
/// "No daemon running" when `procs` holds no daemon; "daemon still running"
/// when a target is alive after SIGKILL.
///
/// Test: `stop_terminates_the_daemon_and_spares_a_stdio_bridge`,
/// `stop_reports_no_daemon_when_only_bridges_run`,
/// `stop_fails_when_a_daemon_is_still_alive_after_sigkill`.
pub(crate) fn stop_daemons_in(procs: &[ProcInfo], me: u32, grace: Duration) -> Result<()> {
    let targets = daemon_pids_in(procs, me);
    if targets.is_empty() {
        bail!("No daemon running");
    }

    println!(
        "{} Stopping trusty-memory daemon ({} process(es): {:?})…",
        "⟳".cyan(),
        targets.len(),
        targets
    );

    // Phase 1: SIGTERM all targets.
    for pid in &targets {
        let _ = send_signal(*pid, "TERM");
    }

    // Phase 2: poll up to `grace` for every targeted PID to exit.
    let deadline = Instant::now() + grace;
    loop {
        std::thread::sleep(Duration::from_millis(100));
        if !targets.iter().any(|p| pid_alive(*p)) {
            println!("{} Daemon stopped", "✓".green());
            return Ok(());
        }
        if Instant::now() >= deadline {
            break;
        }
    }

    // Phase 3: SIGKILL anything still alive.
    let stragglers: Vec<u32> = targets.iter().copied().filter(|p| pid_alive(*p)).collect();
    if !stragglers.is_empty() {
        println!(
            "{} {} process(es) ignored SIGTERM — sending SIGKILL: {:?}",
            "⚠".yellow(),
            stragglers.len(),
            stragglers
        );
        for pid in &stragglers {
            let _ = send_signal(*pid, "KILL");
        }
        std::thread::sleep(Duration::from_millis(500));
    }

    let alive: Vec<u32> = targets.iter().copied().filter(|p| pid_alive(*p)).collect();
    if !alive.is_empty() {
        // #277 MEDIUM-4: a caller that goes on after `stop` must not meet a
        // live daemon, so a survivor is an error, not a warning.
        bail!(
            "daemon still running after SIGKILL ({} process(es): {alive:?})",
            alive.len()
        );
    }
    println!("{} Daemon stopped", "✓".green());
    Ok(())
}

/// Remove the stale `~/.trusty-memory/http_addr` after a successful stop.
///
/// Why: the daemon writes its address on bind but does not clean it up on
/// SIGKILL, so a CLI client reading the file next would chase a dead port
/// for the discovery timeout. Best-effort: an I/O error here just gets
/// silently swallowed because the daemon is already down — the next `start`
/// will overwrite the file with a fresh address anyway.
/// What: locates the file via `trusty_common::resolve_data_dir` and
/// `fs::remove_file`s it.
/// Test: covered indirectly by the stop integration path.
fn cleanup_addr_file() {
    if let Ok(dir) = trusty_common::resolve_data_dir("trusty-memory") {
        let _ = std::fs::remove_file(dir.join("http_addr"));
    }
}

/// One process-table row: pid, executable basename, argv.
#[derive(Debug, Clone)]
pub(crate) struct ProcInfo {
    pub pid: u32,
    pub name: String,
    pub argv: Vec<String>,
}

/// What a `trusty-memory` process is, read from its argv.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProcessRole {
    /// `serve --foreground` / `serve --http[=ADDR]`: the resident daemon, the
    /// one long-lived process that opens palaces.
    Daemon,
    /// Bare `serve` / `serve --stdio`: a per-session MCP bridge that never
    /// opens redb (#1078) and is never re-spawned by its client (#8351).
    StdioBridge,
    /// Any other subcommand.
    Other,
}

/// Classify a `trusty-memory` argv the way `main::serve_mode` dispatches it.
///
/// Why (#277): since #5267 bare `serve` is the stdio bridge, so "argv contains
/// `serve`" no longer means "the daemon". Every Claude session runs a bridge.
/// What: the subcommand is the first argument after argv\[0\] that is not a
/// flag (the only global flag, `-v`, takes no value). Under `serve`,
/// `--stdio` wins; otherwise `--foreground` or `--http[=ADDR]` selects the
/// daemon and no transport flag selects the bridge.
/// Test: `classify_argv_separates_the_daemon_from_stdio_bridges`.
pub(crate) fn classify_argv(argv: &[String]) -> ProcessRole {
    let args = argv.get(1..).unwrap_or_default();
    let Some(sub) = args.iter().position(|a| !a.starts_with('-')) else {
        return ProcessRole::Other;
    };
    if args[sub] != "serve" {
        return ProcessRole::Other;
    }
    let flags = &args[sub + 1..];
    let has = |f: &str| flags.iter().any(|a| a == f);
    if has("--stdio") {
        ProcessRole::StdioBridge
    } else if has("--foreground")
        || flags
            .iter()
            .any(|a| a == "--http" || a.starts_with("--http="))
    {
        ProcessRole::Daemon
    } else {
        ProcessRole::StdioBridge
    }
}

/// The daemon PIDs in `procs`, excluding `me`.
///
/// Why: the decision, separated from the process-table read so a test can
/// inject the table.
/// What: keeps rows whose executable basename is `trusty-memory` (so `cargo
/// run -p trusty-memory -- serve` is never matched) and whose argv classifies
/// as [`ProcessRole::Daemon`]. Stdio bridges are excluded: they hold no
/// palace, and killing one strands its client session without memory tools.
/// Test: `daemon_pids_in_returns_only_daemon_mode_serve_processes`,
/// `daemon_pids_in_is_empty_when_only_bridges_run`.
pub(crate) fn daemon_pids_in(procs: &[ProcInfo], me: u32) -> Vec<u32> {
    let mut out: Vec<u32> = procs
        .iter()
        .filter(|p| p.pid != me && p.name == "trusty-memory")
        .filter(|p| classify_argv(&p.argv) == ProcessRole::Daemon)
        .map(|p| p.pid)
        .collect();
    out.sort_unstable();
    out
}

/// Read the process table with each process' argv loaded.
///
/// Why (#277): `ProcessRefreshKind::nothing()` and `refresh_processes` never
/// load argv, so `cmd()` was always empty and the scan matched nothing.
/// What: one refresh with `with_cmd(UpdateKind::Always)`.
/// Test: `find_daemon_pids_finds_a_live_serve_foreground_process`.
pub(crate) fn list_processes() -> Vec<ProcInfo> {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    let mut sys = System::new();
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always),
    );
    sys.processes()
        .iter()
        .map(|(pid, p)| ProcInfo {
            pid: pid.as_u32(),
            name: p.name().to_string_lossy().into_owned(),
            argv: p
                .cmd()
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect(),
        })
        .collect()
}

/// Every live `trusty-memory` daemon PID, excluding this process.
///
/// Why: the daemon writes no PID file, so the process table is the source of
/// truth for `stop` and for `import kuzu`'s live-daemon refusal.
/// What: [`daemon_pids_in`] over [`list_processes`].
/// Test: `find_daemon_pids_finds_a_live_serve_foreground_process`.
pub(crate) fn find_daemon_pids() -> Vec<u32> {
    daemon_pids_in(&list_processes(), std::process::id())
}

/// Send a POSIX signal to a PID by shelling out to `/bin/kill`.
///
/// Why: avoid pulling in `nix` just for this — the crate already runs
/// `colored`-friendly user output, and `kill -SIGNAL pid` is universally
/// available on every Unix `trusty-memory` is supported on (macOS, Linux).
/// What: spawns `kill -<sig> <pid>` and returns an error if the exit status
/// is non-zero.
/// Test: covered indirectly by the stop integration path.
#[cfg(unix)]
fn send_signal(pid: u32, sig: &str) -> std::io::Result<()> {
    let status = std::process::Command::new("kill")
        .arg(format!("-{sig}"))
        .arg(pid.to_string())
        .status()?;
    if !status.success() {
        return Err(std::io::Error::other(format!(
            "kill -{sig} {pid} exited {status}"
        )));
    }
    Ok(())
}

#[cfg(not(unix))]
fn send_signal(_pid: u32, _sig: &str) -> std::io::Result<()> {
    Err(std::io::Error::other(
        "signals unsupported on this platform",
    ))
}

/// Check whether a PID is still alive (Unix only).
///
/// Why: the SIGTERM-then-SIGKILL poll loop needs a portable "is this PID
/// alive?" probe. `kill(pid, 0)` returns success when the process exists
/// and EPERM when it exists but we cannot signal it — both count as "alive"
/// for the purposes of the poll.
/// What: invokes `kill -0 <pid>` via `Command` so we do not pull in `nix`.
/// Test: covered indirectly by the stop integration path.
#[cfg(unix)]
fn pid_alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .arg("-0")
        .arg(pid.to_string())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn pid_alive(_pid: u32) -> bool {
    true
}

// launchd exists only on macOS; elsewhere `stop` is the table scan alone.
#[cfg(target_os = "macos")]
#[path = "stop_launchd.rs"]
pub(crate) mod launchd;

// #9140: what `stop` may signal under TRUSTY_DATA_DIR_OVERRIDE.
#[path = "stop_sandbox.rs"]
pub(crate) mod sandbox;

#[cfg(test)]
#[path = "stop_tests.rs"]
mod tests;
