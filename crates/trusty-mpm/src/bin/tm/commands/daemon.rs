//! Daemon lifecycle command handlers: start, stop, restart, status probes.
//!
//! Why: daemon lifecycle operations (start/stop/restart, PID discovery,
//! signal helpers, status printing) form a coherent group that benefits from
//! its own file. The heavier "boot and serve" side (`run_daemon` and its
//! private helpers) lives in `daemon_run.rs` to keep both files under the
//! 500-line cap.
//! What: `print_status`, `daemon_healthy`, `start`, `restart`, `stop_daemon`,
//! `cleanup_lock_file`, `send_signal`, `pid_alive`. Re-exports `run_daemon`
//! from the sibling `daemon_run` module; `daemon_stop` selects and signals the
//! one daemon bound to this env's socket (#12226).
//! Test: `cli_parses_daemon_*` parse tests; the bind/serve and spawn/wait
//! paths are exercised by the daemon e2e suite; the stop selector by
//! `daemon_stop_tests.rs`.

#[path = "daemon_run.rs"]
mod daemon_run;
pub(crate) use daemon_run::run_daemon;
#[path = "daemon_stop.rs"]
mod daemon_stop;

use serde::Deserialize;

use crate::formatters::session::short_id;
use crate::types::SessionRow;

/// Find the git repository root for a working directory path.
///
/// Why: grouping sessions by git root avoids showing one row per session for the
/// same project and makes large fleets more readable (#1839 Fix 5).
/// What: runs `git -C <workdir> rev-parse --show-toplevel`; returns the git root
/// as a `String` on success, or the original `workdir` when not inside a repo.
/// A blank or whitespace-only `workdir` returns "" and spawns no git.
/// Test: `group_sessions_by_git_root_no_git` verifies the fallback;
/// `git_root_for_blank_workdir_is_blank` the blank case.
pub(crate) fn git_root_for(workdir: &str) -> String {
    // #13907: `git -C ""` runs in the caller's cwd and answers ITS repo.
    if workdir.trim().is_empty() {
        return String::new();
    }
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(workdir)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .ok()
        .filter(|o| o.status.success());
    match out {
        Some(o) => String::from_utf8_lossy(&o.stdout).trim().to_string(),
        None => workdir.to_string(),
    }
}

/// Group sessions by their git repository root, with the CWD repo listed first.
///
/// Why: `tm status` previously dumped one line per session with no grouping,
/// making large fleets difficult to scan (#1839). Grouping by git root lets
/// the operator immediately see which project each session belongs to.
/// What: for each session derives its git root via `git_root_for`, memoizing
/// results in a `HashMap` keyed by `workdir` so each unique working directory
/// spawns at most one `git rev-parse` subprocess (O(unique_dirs) instead of
/// O(n) subprocess spawns for n sessions). Builds a `Vec<(root, sessions)>`
/// sorted by root path, with the CWD's repo first.
/// Sessions whose workdir is not inside a git repo use `workdir` as the key.
/// A blank workdir keys on `project_path`, else on [`UNASSIGNED_GROUP`].
/// Test: `group_sessions_by_git_root_cwd_first`,
/// `blank_workdir_groups_under_project_path_for_any_cwd`,
/// `blank_workdir_without_project_is_unassigned`.
pub(crate) fn group_by_git_root<'a>(
    sessions: &'a [SessionRow],
    cwd_root: &str,
) -> Vec<(String, Vec<&'a SessionRow>)> {
    use std::collections::{BTreeMap, HashMap};
    // Memoize git_root_for: many sessions may share the same workdir, but even
    // when they don't, adjacent sessions often live in the same repo. One
    // subprocess per unique workdir instead of one per session row.
    let mut cache: HashMap<&str, String> = HashMap::new();
    let mut map: BTreeMap<String, Vec<&SessionRow>> = BTreeMap::new();
    for s in sessions {
        // #13907: a blank workdir has no folder; never fall back to the cwd.
        let key = if s.workdir.trim().is_empty() {
            blank_workdir_key(s)
        } else {
            cache
                .entry(s.workdir.as_str())
                .or_insert_with(|| git_root_for(&s.workdir))
                .clone()
        };
        map.entry(key).or_default().push(s);
    }
    let mut groups: Vec<(String, Vec<&SessionRow>)> = map.into_iter().collect();
    // Move the CWD's repo to the front for quick orientation.
    if let Some(pos) = groups.iter().position(|(k, _)| k == cwd_root) {
        let cwd_group = groups.remove(pos);
        groups.insert(0, cwd_group);
    }
    groups
}

/// Group key for sessions with neither a workdir nor a project (#13907).
pub(crate) const UNASSIGNED_GROUP: &str = "(unassigned)";

/// Group key for a blank-workdir row: its non-blank `project_path`, else
/// [`UNASSIGNED_GROUP`]. Independent of the caller's cwd (#13907).
/// Test: `blank_workdir_without_project_is_unassigned`.
fn blank_workdir_key(s: &SessionRow) -> String {
    match s.project_path.as_deref().map(str::trim) {
        Some(p) if !p.is_empty() => p.to_string(),
        _ => UNASSIGNED_GROUP.to_string(),
    }
}

/// Print the daemon health line, session listing, and Telegram-bot note.
///
/// Why: `status` and `start` must show identical state; sharing one printer
/// keeps the two outputs from drifting and adds the Telegram note in one place.
/// What: prints `daemon: ok`, sessions grouped by git repository root (CWD's
/// repo first, with `*` annotation), then `Telegram bot active` when a bot
/// token is resolvable from the environment or a local env file.
/// Test: covered indirectly by running `tm status` / `tm start` against a live
/// daemon; Telegram token resolution is tested in `trusty-mpm-telegram`.
pub(crate) async fn print_status(client: &reqwest::Client, url: &str) -> anyhow::Result<()> {
    println!("daemon: ok");
    print_sessions(&trusty_mpm::client::DaemonClient::with_client(
        client.clone(),
        url,
    ))
    .await
}

/// Print the session listing and Telegram-bot note, with no health line.
///
/// Why (#8025): `tm status` now derives the daemon line from the SAME `/health`
/// probe `tm doctor` uses, so it must print the listing without a second,
/// possibly contradictory health verdict of its own. Splitting the listing out
/// leaves `print_status` — and therefore `tm start` — byte-identical.
/// What: `GET /sessions`, grouped by git repository root (CWD's repo first,
/// with a `*` annotation), then `Telegram bot active` when a bot token is
/// resolvable. `Err` on any transport or non-2xx, which the caller reports as
/// an unavailable LISTING rather than as an unreachable daemon.
/// Test: `status_reports_the_live_daemon_when_the_listing_fails` in
/// `status_daemon_tests.rs` drives the failing-listing half.
pub(crate) async fn print_sessions(
    daemon: &trusty_mpm::client::DaemonClient,
) -> anyhow::Result<()> {
    #[derive(Deserialize)]
    struct Body {
        sessions: Vec<SessionRow>,
    }
    let body: Body = daemon
        .get("/sessions")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;

    // Determine the CWD's git root for highlighting.
    let cwd = std::env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let cwd_root = git_root_for(&cwd);

    // #13910: the live and superseded counts precede the listing.
    println!(
        "{}",
        super::status_daemon::session_counts_line(&body.sessions)
    );
    let groups = group_by_git_root(&body.sessions, &cwd_root);
    for (root, sessions) in &groups {
        let marker = if root == &cwd_root { " *" } else { "" };
        println!("---- {} ({} session(s)){marker} ----", root, sessions.len());
        for s in sessions {
            let status = s.status.as_str().unwrap_or("unknown");
            println!(
                "  {} {} {} ({} delegations)",
                short_id(&s.id),
                status,
                s.workdir,
                s.active_delegations
            );
        }
    }

    if trusty_mpm::telegram::resolve_token("TELEGRAM_BOT_TOKEN").is_some() {
        println!("Telegram bot active");
    }
    Ok(())
}

/// Probe the daemon for liveness over its socket.
///
/// Why: both `start` (to decide whether to spawn) and the post-spawn wait loop
/// need a single yes/no liveness check; factoring it out keeps the two call
/// sites identical and the intent obvious.
/// What: `mpm.health` then `mpm.sessions.list` over the socket `url` locates
/// (#6288), `true` only when both answer. Over the socket nothing but the
/// daemon can answer, so the second probe is no longer a port-sharing guard;
/// it stays so a daemon that serves health but not its registry reads down.
/// Test: covered indirectly by running `tm start` against a live/dead daemon;
/// the logic mirrors the probe already used by `status`.
pub(crate) async fn daemon_healthy(client: &reqwest::Client, url: &str) -> bool {
    let daemon = trusty_mpm::client::DaemonClient::with_client(client.clone(), url);
    for route in ["/health", "/sessions"] {
        match daemon.get(route).send().await {
            Ok(r) if r.status().is_success() => {}
            _ => return false,
        }
    }
    true
}

/// The line `tm start` prints when the daemon is already up.
///
/// Why (#6869): this printed `Daemon already running on <resolved url>`, the
/// third site still putting the daemon's address in front of the operator.
/// Rendering it through a function that TAKES the URL and puts none of it in
/// the result is what makes "no address survives into the line" assertable for
/// any address the discovery chain can produce — a later `format!("… on
/// {check_url}")` fails the test rather than shipping.
/// What: returns [`daemon_run::ALREADY_RUNNING_NOTICE`] verbatim, so `tm start`
/// and `tm daemon` say the same thing from one constant. The caller logs the
/// URL at debug level.
/// Test: `start_already_running_line_names_no_address`.
fn already_running_line(_check_url: &str) -> String {
    daemon_run::ALREADY_RUNNING_NOTICE.to_string()
}

/// `start` subcommand — ensure the daemon is running, then show status.
///
/// Why: operators want one command that is safe to run repeatedly — it brings
/// the daemon up if it is down and is a no-op (just status) if it is already
/// up, so `tm start` can sit in shell profiles and setup scripts on a host where
/// launchd does NOT own the daemon. Where launchd DOES own it, `tm start` is the
/// wrong verb and now says so rather than racing launchd (#4230), so it is no
/// longer appropriate in a shell profile on such a host — use `launchctl` there.
/// What: probes `/health`; if healthy, prints [`already_running_line`] plus the
/// same listing as `tm status`. If not, opens `~/.trusty-mpm/daemon.log`, spawns
/// `tm daemon` detached with stdout/stderr appended to that log, polls `/health`
/// for up to 5 seconds, then prints "Starting daemon... done" and the status.
/// Neither branch names an address any more (#6869); both log the resolved URL
/// at debug level instead.
///
/// #4230: refuses to spawn at all when a trusty-mpm launchd unit is registered.
/// This was the ONE client-side daemon-spawn path with no launchd awareness —
/// the stdio bridge has had `no_spawn` since #2486 and `guided_autostart` has
/// nudged launchd since #1900 — and it is the path that produced the #4230
/// orphan.
/// Test: `cli_parses_start` covers parsing; the refusal decision and message are
/// covered by `launchd_probe`'s `daemon_label_*` and `cli_spawn_refusal_*` tests;
/// the spawn/wait path is exercised by running `tm start` against a clean
/// environment.
pub(crate) async fn start(client: &reqwest::Client, url: &str) -> anyhow::Result<()> {
    // #6288: `url` is the daemon socket locator; the lock file's TCP address
    // is no longer read by any client.
    let check_url = url.to_string();
    if daemon_healthy(client, &check_url).await {
        // #6869: the resolved URL goes to the log, not to the operator.
        tracing::debug!("daemon already running at {check_url}");
        println!("{}", already_running_line(&check_url));
        return print_status(client, &check_url).await;
    }

    // #4230: nothing is serving, but launchd may still OWN the daemon. Spawning
    // a detached `tm daemon` here is exactly how the #4230 orphan was created —
    // it seized :7880 for two days while `com.trusty.mpm` reported `not running`,
    // so a fresh signed install verified green against a stale 1.0.2 image. Bail
    // out with the launchctl verb instead of racing launchd. The label is
    // resolved rather than assumed so the recipe names a unit that exists here.
    //
    // #5623: a `LaunchAgents` that could not be read also refuses here — it used
    // to read as "no unit registered" and wave the spawn straight through.
    if let Some(msg) = crate::commands::launchd_probe::cli_spawn_refusal() {
        anyhow::bail!(msg);
    }
    // #9556: a sandbox never spawns a plain `tm daemon` on the host default.
    trusty_mpm::core::refuse_daemon_spawn_when_isolated()?;

    // Resolve the log file under `~/.trusty-mpm/`, creating the dir if absent.
    let root = trusty_mpm::core::paths::FrameworkPaths::default().root;
    std::fs::create_dir_all(&root)?;
    let log_path = root.join("daemon.log");
    let stdout = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)?;
    let stderr = stdout.try_clone()?;

    // Spawn `tm daemon` detached, pointed at our own binary so the spawned
    // daemon is always the same build as this CLI. We do NOT pass TRUSTY_MPM_ADDR
    // — the daemon picks its own port (falling back to ephemeral if needed) and
    // records the actual address in the lock file. We discover it from there.
    let lock_path = trusty_mpm::core::lock_file_path();
    // Remove any stale lock file before spawning so we can detect the new write.
    let _ = std::fs::remove_file(&lock_path);
    let exe = std::env::current_exe()?;
    // Set a stable cwd so the spawned daemon never inherits a deleted directory.
    let stable_dir = dirs::home_dir().unwrap_or_else(|| std::path::PathBuf::from("/"));
    let mut cmd = std::process::Command::new(&exe);
    cmd.arg("daemon")
        .current_dir(&stable_dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(stdout))
        .stderr(std::process::Stdio::from(stderr));
    // #8783: own session, so a group kill aimed at this CLI spares the daemon.
    trusty_common::daemon_guard::start_in_new_session(&mut cmd).spawn()?;

    // Poll the daemon socket for up to 5 seconds (#6288: the socket path is
    // fixed, so there is no address to rediscover).
    print!("Starting daemon... ");
    use std::io::Write as _;
    std::io::stdout().flush().ok();
    let mut healthy = false;
    let actual_url = url.to_string();
    for _ in 0..10 {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        if daemon_healthy(client, &actual_url).await {
            healthy = true;
            break;
        }
    }
    if healthy {
        println!("done");
        // #6869: the bound address is a discovery detail — clients read it
        // from the lock file, so it goes to the log rather than to stdout.
        tracing::debug!("daemon listening on {actual_url}");
    } else {
        println!("failed");
        println!(
            "daemon did not become healthy within 5s; see {}",
            log_path.display()
        );
        return Ok(());
    }

    print_status(client, &actual_url).await
}

/// `restart` subcommand — stop the running daemon, then start a new one.
///
/// Why: a restart cycle is needed after config changes; running `stop` then
/// `start` manually has a gap where the daemon is unreachable.
/// What: if the daemon is healthy, stops the one daemon bound to `url`'s
/// socket through the same selector and signalling as `stop_daemon`, then
/// calls `start`.
///
/// #4230: the launchd check happens BEFORE the stop, not after. `start`
/// refuses to spawn when launchd owns the daemon, so checking only there would
/// tear the supervised daemon down and then decline to bring it back — worse
/// than the pre-fix behaviour. SIGTERM is also the pre-existing route into the
/// #4230 state: it makes the launchd job exit 0, and `KeepAlive
/// {SuccessfulExit: false}` means launchd deliberately does NOT respawn it.
///
/// #12226: this used `pkill -f "tm daemon"` and `pkill -f "trusty-mpm daemon"`,
/// which signal every daemon on the host, whatever socket it serves.
/// Test: `cli_infers_abbreviated_subcommands` covers `restart` parsing (there is
/// no `cli_parses_restart`); the refusal decision and message are covered by
/// `launchd_probe`'s `daemon_label_*` and `cli_spawn_refusal_*` tests; the stop
/// half by `stop_scoped_to_one_socket_leaves_the_other_daemon_running`.
pub(crate) async fn restart(client: &reqwest::Client, url: &str) -> anyhow::Result<()> {
    // #5623: refuses on an unreadable `LaunchAgents` too — see `start`.
    if let Some(msg) = crate::commands::launchd_probe::cli_spawn_refusal() {
        anyhow::bail!(msg);
    }
    // #9556: refuse before any signal, not only before the spawn.
    trusty_mpm::core::refuse_daemon_spawn_when_isolated()?;
    if daemon_healthy(client, url).await {
        // #12226: the daemon bound to this env's socket, never a name match.
        let socket = daemon_stop::env_socket(url)?;
        let pid = daemon_stop::bound_daemon_pid(&socket).await?;
        print!("Stopping daemon (pid {pid})... ");
        use std::io::Write as _;
        std::io::stdout().flush().ok();
        if daemon_stop::terminate(pid).await == daemon_stop::Terminated::Survived {
            println!("failed");
            anyhow::bail!("daemon pid {pid} outlived SIGKILL; not starting a second daemon");
        }
        cleanup_lock_file(&[pid]);
        println!("done");
    }
    start(client, url).await
}

/// `stop` subcommand — terminate the daemon bound to this env's socket.
///
/// Why: pairs with `start` so operators can shut the daemon down without a
/// full `restart` cycle. Mirrors `trusty-search stop` and `trusty-memory
/// stop` so the three daemons share a single mental model.
/// #12226: targets were chosen by process name, so a stop under a sandbox env
/// also stopped the host daemon. The socket `url` names is this env's daemon.
/// What: resolves `url` to its socket ([`daemon_stop::env_socket`]), reads
/// the listener's pid from the kernel ([`daemon_stop::bound_daemon_pid`]) and
/// stops that pid alone ([`daemon_stop::terminate`]: SIGTERM, 5 s, SIGKILL).
/// No daemon bound there is an error that names the socket; nothing is
/// signalled. A survivor of SIGKILL is an error too. On exit it removes the
/// lock and the autostart pidfile only where they name the stopped pid.
///
/// #4230 (review, MEDIUM-2): `stop` is deliberately NOT refused — stopping the
/// daemon is a legitimate thing to ask for — but it IS the last unblocked route
/// into the #4230 precursor state, so it now says so. Its SIGTERM makes a
/// launchd-owned daemon exit 0, and the plist's
/// `KeepAlive {SuccessfulExit: false}` means launchd deliberately does not
/// respawn it. That is exactly how the incident's `com.trusty.mpm` came to report
/// `not running` for four days before anything else went wrong. The warning names
/// the command that brings it back.
/// Test: `cli_parses_stop`; the hint's resolution logic is covered by
/// `launchd_probe`'s `restart_command_*` tests; the selection and signalling by
/// `stop_scoped_to_one_socket_leaves_the_other_daemon_running` and
/// `stop_with_no_daemon_bound_names_the_socket_and_stops_nothing`.
pub(crate) async fn stop_daemon(url: &str) -> anyhow::Result<()> {
    // #12226: the one daemon bound to this env's socket, never a name match.
    let socket = daemon_stop::env_socket(url)?;
    let pid = daemon_stop::bound_daemon_pid(&socket).await?;
    println!(
        "Stopping trusty-mpm daemon (pid {pid}, socket {})…",
        socket.display()
    );

    // #4230: launchd will NOT bring this back on its own — the plist sets
    // `KeepAlive {SuccessfulExit: false}` and a SIGTERM stop exits 0.
    // #5623: the undeterminable arm says so rather than staying silent — silence
    // here reads as "no launchd unit", and the operator walks away from a stopped
    // daemon believing nothing owns it.
    // #12226: an isolated env stops its own daemon, which launchd never owns.
    let probe = if trusty_mpm::core::isolated_environment() {
        crate::commands::launchd_probe::DaemonLabelProbe::NotRegistered
    } else {
        crate::commands::launchd_probe::daemon_launchd_label()
    };
    match probe {
        crate::commands::launchd_probe::DaemonLabelProbe::Registered(label) => println!(
            "note: launchd unit `{label}` owns this daemon and will NOT respawn it \
             (KeepAlive.SuccessfulExit=false). Bring it back with `{}` — issue #4230.",
            crate::commands::launchd_probe::daemon_restart_command_for(Some(&label))
        ),
        crate::commands::launchd_probe::DaemonLabelProbe::Undeterminable => println!(
            "note: `~/Library/LaunchAgents` could not be read, so whether a launchd unit \
             owns this daemon is unknown. If one does, it will NOT respawn it \
             (KeepAlive.SuccessfulExit=false) — issue #4230."
        ),
        crate::commands::launchd_probe::DaemonLabelProbe::NotRegistered => {}
    }

    match daemon_stop::terminate(pid).await {
        daemon_stop::Terminated::OnTerm => {}
        daemon_stop::Terminated::OnKill => println!("pid {pid} ignored SIGTERM — sent SIGKILL"),
        daemon_stop::Terminated::Survived => {
            anyhow::bail!("daemon pid {pid} is still alive after SIGKILL")
        }
    }
    println!("Daemon stopped");
    cleanup_lock_file(&[pid]);
    Ok(())
}

/// Remove the `~/.trusty-mpm/daemon.lock` left by the daemons we just stopped.
///
/// Why: the daemon writes its lock file on bind and removes it on graceful
/// shutdown, but SIGKILL leaves it behind; the next `tm status` call would
/// then chase a dead address through the discovery timeout.
/// Why `stopped` (#1731): this used to delete whatever file sat at the path.
/// A daemon that started between the SIGTERM and this call owns a valid record,
/// and deleting it strands a live daemon with no lock file.
/// What: removes the record only when it names one of `stopped`, then the
/// guided-autostart pidfile on the same condition (#12226).
/// Test: `remove_lock_owned_by_keeps_newer_daemons_record` in
/// `trusty_mpm::core::daemon_identity`; the stop path is covered by the stop
/// integration path.
pub(crate) fn cleanup_lock_file(stopped: &[u32]) {
    trusty_mpm::core::daemon_identity::remove_lock_owned_by(stopped);
    // Also drop the guided-autostart pidfile so a stale PID from a prior raw
    // fallback spawn does not mislead `tm`'s tooling after the daemon stops (#1900).
    let root = trusty_mpm::core::paths::FrameworkPaths::default().root;
    // #12226: only the stopped daemon's record; a sandbox stop keeps the host's.
    super::guided_autostart::remove_autostart_pidfile_owned_by(&root, stopped);
}

/// Send a POSIX signal to a PID by shelling out to `/bin/kill`.
///
/// Why: avoid adding a `nix` dependency for the sole purpose of sending
/// SIGTERM / SIGKILL. `kill -SIGNAL pid` is universally available on
/// every Unix the daemon supports (macOS, Linux).
/// What: spawns `kill -<sig> <pid>` and returns an error if the exit
/// status is non-zero.
/// Test: covered indirectly by the stop integration path.
#[cfg(unix)]
pub(crate) fn send_signal(pid: u32, sig: &str) -> std::io::Result<()> {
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
pub(crate) fn send_signal(_pid: u32, _sig: &str) -> std::io::Result<()> {
    Err(std::io::Error::other(
        "signals unsupported on this platform",
    ))
}

/// Check whether a PID is still alive.
///
/// Why: the SIGTERM-then-SIGKILL poll loop needs a "is this PID alive?" probe.
/// #1731: this spawned a `kill -0` subprocess per PID per poll iteration and
/// was the crate's second answer to the question; both now route through the
/// `kill(pid, 0)` syscall in `core::daemon_identity`.
/// Test: `pid_alive_true_for_self` in `trusty_mpm::core::daemon_identity`.
pub(crate) fn pid_alive(pid: u32) -> bool {
    trusty_mpm::core::daemon_identity::pid_alive(pid)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Why (#6869): `tm start` was the third site still printing the daemon's
    /// address, after the welcome banner and the `tm daemon` startup guard.
    /// What: renders the already-running line for the default port and for a
    /// non-default one — a test pinning only 7880 would still pass against a
    /// hardcoded default — and asserts neither address reaches the operator,
    /// that the line still names the daemon, and that `tm start` and
    /// `tm daemon` render the one shared constant rather than two copies.
    /// Test: this is the test.
    #[test]
    fn start_already_running_line_names_no_address() {
        for url in [
            trusty_mpm::core::DEFAULT_DAEMON_URL,
            "http://127.0.0.1:9911",
        ] {
            let line = already_running_line(url);
            for needle in ["7880", "9911", "127.0.0.1", "http://", ":"] {
                assert!(
                    !line.contains(needle),
                    "`tm start` must not print {needle:?} for {url}: {line}"
                );
            }
            assert!(
                line.contains("trusty-mpm daemon is already running"),
                "the operator must still be told what happened: {line}"
            );
            assert_eq!(
                line,
                daemon_run::ALREADY_RUNNING_NOTICE,
                "`tm start` and `tm daemon` must render the one shared constant"
            );
        }
    }

    fn make_session(workdir: &str) -> SessionRow {
        SessionRow {
            id: serde_json::json!({"0": "00000000-0000-0000-0000-000000000000"}),
            workdir: workdir.to_string(),
            status: serde_json::json!("active"),
            active_delegations: 0,
            project_path: None,
            superseded: false,
        }
    }

    #[test]
    fn group_sessions_by_git_root_no_git() {
        // A path with no .git ancestor: the workdir itself is the key.
        let sessions = vec![make_session("/tmp/no-git-dir")];
        let groups = group_by_git_root(&sessions, "/tmp/no-git-dir");
        assert_eq!(groups.len(), 1, "one group for the single session");
        assert_eq!(groups[0].0, "/tmp/no-git-dir");
        assert_eq!(groups[0].1.len(), 1);
    }

    #[test]
    fn group_sessions_by_git_root_cwd_first() {
        // Two sessions in different roots: cwd_root should be listed first.
        let sessions = vec![
            make_session("/tmp/alpha-dir"),
            make_session("/tmp/beta-dir"),
        ];
        // Force the git_root_for fallback by using dirs that don't have .git.
        let groups = group_by_git_root(&sessions, "/tmp/beta-dir");
        // beta-dir is the cwd_root → it should be first.
        assert_eq!(groups[0].0, "/tmp/beta-dir", "cwd_root group must be first");
    }

    #[test]
    fn group_sessions_same_root_together() {
        // Two sessions with the same workdir (same git root) → one group.
        let sessions = vec![make_session("/tmp/same-dir"), make_session("/tmp/same-dir")];
        let groups = group_by_git_root(&sessions, "/tmp/same-dir");
        assert_eq!(groups.len(), 1, "same root → one group");
        assert_eq!(groups[0].1.len(), 2, "two sessions in the group");
    }

    /// Builds a row from wire JSON, so `project_path` rides the real
    /// deserializer the CLI uses on `GET /sessions` (#13907).
    fn wire_session(workdir: &str, project_path: Option<&str>) -> SessionRow {
        serde_json::from_value(serde_json::json!({
            "id": "00000000-0000-0000-0000-000000000000",
            "workdir": workdir,
            "status": "active",
            "project_path": project_path,
        }))
        .expect("a GET /sessions row deserializes")
    }

    /// Why (#13907): `git -C ""` runs in the caller's cwd, so a blank workdir
    /// resolved to whatever repo `tm status` ran from.
    /// What: blank and whitespace-only workdirs answer "" without git.
    /// Test: this is the test.
    #[test]
    fn git_root_for_blank_workdir_is_blank() {
        for blank in ["", "   ", "\t"] {
            assert_eq!(git_root_for(blank), "", "blank workdir {blank:?}");
        }
    }

    /// Why (#13907): a blank-workdir row's group must not follow the caller's
    /// cwd.
    /// What: the row groups under its `project_path`, with count 1, for two
    /// different `cwd_root` values.
    /// Test: this is the test.
    #[test]
    fn blank_workdir_groups_under_project_path_for_any_cwd() {
        let sessions = vec![
            wire_session("", Some("/work/proj-a")),
            make_session("/tmp/zeta-dir"),
        ];
        for cwd_root in ["/tmp/zeta-dir", "/elsewhere/repo"] {
            let groups = group_by_git_root(&sessions, cwd_root);
            let (key, rows) = groups
                .iter()
                .find(|(_, rows)| rows.iter().any(|r| r.workdir.is_empty()))
                .expect("the blank-workdir row is grouped");
            assert_eq!(key, "/work/proj-a", "cwd_root {cwd_root}");
            assert_eq!(rows.len(), 1, "cwd_root {cwd_root}");
        }
    }

    /// Why (#13907): with no workdir and no project there is no folder to
    /// name, so the row needs one fixed, labelled group.
    /// What: blank workdir plus missing or blank `project_path` lands in
    /// `(unassigned)` regardless of `cwd_root`.
    /// Test: this is the test.
    #[test]
    fn blank_workdir_without_project_is_unassigned() {
        let sessions = vec![wire_session("", None), wire_session("  ", Some(" "))];
        for cwd_root in ["/tmp/zeta-dir", ""] {
            let groups = group_by_git_root(&sessions, cwd_root);
            assert_eq!(groups.len(), 1, "cwd_root {cwd_root:?}");
            assert_eq!(groups[0].0, "(unassigned)", "cwd_root {cwd_root:?}");
            assert_eq!(groups[0].1.len(), 2, "cwd_root {cwd_root:?}");
        }
    }

    #[test]
    fn git_root_for_nonexistent_path_returns_workdir() {
        let path = "/tmp/definitely-not-a-git-repo-xyzzy-12345";
        let result = git_root_for(path);
        assert_eq!(result, path, "non-git path must fall back to workdir");
    }
}
