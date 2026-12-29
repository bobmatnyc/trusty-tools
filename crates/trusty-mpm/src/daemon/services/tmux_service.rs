//! tmux I/O business logic.
//!
//! Why: the HTTP handlers embedded tmux discovery, pane capture, session
//! listing, and adoption directly. Each of those is "discover the driver, run
//! one operation, decide what a failure means" — a pattern worth consolidating
//! so the handlers stop repeating the discover-or-degrade dance.
//! What: [`TmuxService`] is a stateless namespace of associated functions for
//! the daemon's tmux operations; capture degrades to an empty string when tmux
//! is absent, while the listing operations surface [`DaemonError`].
//! Test: `cargo test -p trusty-mpm-daemon services::tmux` covers the
//! tmux-absent degradation paths (the only ones reachable without a tmux host).

use std::path::Path;
use std::process::Command;

use crate::core::external_session::ExternalSession;
use crate::core::session::Session;
use crate::core::tmux::TmuxTarget;

use crate::daemon::error::DaemonError;
use crate::daemon::tmux::{AdoptedSession, SessionSnapshot, TmuxDriver};

/// Stateless façade over the daemon's tmux operations.
///
/// Why: tmux work needs no state, only the rules for what a failure means;
/// associated functions keep call sites terse (`TmuxService::capture(..)`).
/// What: capture / list / adopt / snapshot, each wrapping a [`TmuxDriver`] call
/// with the daemon's failure policy.
/// Test: the module's `#[cfg(test)]` suite.
/// Map a [`TmuxDriver::discover`] failure onto the right [`DaemonError`] (#5784).
///
/// Why: a scratch-environment refusal is not a missing session. Collapsing it
/// into `SessionNotFound` answered "that session does not exist" — HTTP 404 —
/// to an operator whose real problem is a reassigned `$HOME`, and buried the
/// variable that lifts the gate. This crate's own gate doc says a silent skip
/// is its own trap; this was that trap.
/// What: asks the gate directly rather than sniffing `discover`'s error text,
/// so a refusal becomes `TmuxUnavailable` carrying the full reason (including
/// `TRUSTY_MPM_ALLOW_HOST_STATE`). Every other failure — tmux genuinely
/// absent — keeps the historical `SessionNotFound` mapping for `name`.
/// Test: `scratch_home_daemon_does_not_spawn_tmux` in
/// `tests/scratch_home_tmux_gate.rs` calls `TmuxService::adopt` under a
/// scratch `$HOME` and asserts the error names the gate, not a missing
/// session.
fn discover_or_session_error(name: &str) -> Result<TmuxDriver, DaemonError> {
    if let Some(reason) = crate::core::tmux_access::tmux_access().skip_reason() {
        return Err(DaemonError::TmuxUnavailable(reason));
    }
    TmuxDriver::discover().map_err(|_| DaemonError::SessionNotFound {
        id: name.to_string(),
    })
}

pub struct TmuxService;

/// Trailing pane lines the input-box probe reads (#8407). The box and its
/// footer sit at the bottom of the pane; a multi-line draft fits well inside.
const INPUT_BOX_PROBE_LINES: u32 = 30;

/// Classify one escaped capture run, reading every failure as "unknown" (#8407).
///
/// Why: a capture that failed says nothing about the box, so it must never
/// read as `empty` — a caller would then overwrite a draft it could not see.
/// What: a spawn error or a non-zero exit is `None`, logged at debug;
/// otherwise the classifier's answer, itself `None` with no `❯` line.
/// Test: `input_box_from_reads_a_suggestion`,
/// `input_box_from_a_failed_capture_is_unknown`.
fn input_box_from(
    name: &str,
    run: std::io::Result<std::process::Output>,
) -> Option<crate::core::input_box::InputBox> {
    match run {
        Ok(out) if out.status.success() => {
            crate::core::input_box::classify_input_box(&String::from_utf8_lossy(&out.stdout))
        }
        Ok(out) => {
            tracing::debug!(
                "#8407: input-box capture for {name} exited {}: {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            );
            None
        }
        Err(e) => {
            tracing::debug!("#8407: input-box capture for {name} failed: {e}");
            None
        }
    }
}

/// The driver on `session`'s own tmux server (#10101).
///
/// Why: since #10850 a legacy `Session` may live on a `tm-ws-*` workspace
/// server, recorded in `Session::tmux_socket`; a driver on the default server
/// reads an empty pane or types into a same-named one.
/// What: [`server_of_socket`](crate::core::tmux_server::server_of_socket)
/// over the stored socket and this process's socket directory, then
/// `discover` and `on_server`. No socket is the default server. `Err` names
/// why — an unroutable socket (logged at warn) or tmux absent (info) — and
/// never falls back to the default server. `op` names the call in the log.
/// Test: `capture_and_send_reach_the_session_server_10101`,
/// `an_unroutable_socket_neither_captures_nor_sends_10101`.
fn session_driver(session: &Session, op: &str) -> Result<TmuxDriver, String> {
    use crate::core::tmux_server::{ambient_socket_dir, server_of_socket};
    let socket = session.tmux_socket.as_deref();
    let server = server_of_socket(socket, &ambient_socket_dir()).inspect_err(|e| {
        tracing::warn!("#10101: {op} for {} refused — {e}", session.tmux_name);
    })?;
    let driver = TmuxDriver::discover().map_err(|_| {
        tracing::info!("tmux unavailable; {op} for {} skipped", session.tmux_name);
        "tmux unavailable".to_owned()
    })?;
    Ok(match server.as_deref() {
        Some(server) => driver.on_server(server),
        None => driver,
    })
}

impl TmuxService {
    /// Capture a session's pane output, degrading to empty when tmux is absent.
    ///
    /// Why: pause / command / output all want recent pane text, but tmux may be
    /// absent (CI) or the session may not be tmux-hosted. None of that is fatal
    /// — the endpoints still succeed, just without captured text. This replaces
    /// the free `capture_pane` function from `api.rs`.
    /// What: captures the last `lines` pane lines on the session's own server
    /// ([`session_driver`]); any failure, an unroutable socket included, is
    /// logged and yields an empty string.
    /// Test: `capture_without_tmux_is_empty`,
    /// `capture_and_send_reach_the_session_server_10101`,
    /// `an_unroutable_socket_neither_captures_nor_sends_10101`.
    pub fn capture(session: &Session, lines: u32) -> String {
        // #10101: the session's own server; an unroutable socket captures nothing.
        let Ok(driver) = session_driver(session, "capture") else {
            return String::new();
        };
        let target = TmuxTarget::session(&session.tmux_name);
        driver.capture(&target, Some(lines)).unwrap_or_else(|e| {
            tracing::warn!("tmux capture failed for {}: {e}", session.tmux_name);
            String::new()
        })
    }

    /// What a session's input box holds, or `None` when that cannot be read (#8407).
    ///
    /// Why: a plain capture shows Claude Code's dim next-prompt suggestion
    /// exactly like a typed draft; only a capture with escape codes can tell
    /// them apart, and callers should not have to parse those.
    /// What: `tmux -u capture-pane -p -e` over the last
    /// [`INPUT_BOX_PROBE_LINES`] lines of the session's pane, classified by
    /// [`classify_input_box`](crate::core::input_box::classify_input_box) via
    /// [`input_box_from`]. `-u` keeps the `❯` glyph intact under a non-UTF-8
    /// locale such as launchd's. The host-state gate applies. #10101: on the
    /// session's own server (`-L <name>` from its stored socket); an
    /// unroutable socket is `None` and runs no tmux.
    /// Test: `input_box_from_*` in this module's tests,
    /// `capture_and_send_reach_the_session_server_10101`.
    pub fn input_box(session: &Session) -> Option<crate::core::input_box::InputBox> {
        use crate::core::tmux_server::{ambient_socket_dir, server_argv, server_of_socket};
        // #10101: the stored socket picks the server; never the default in its place.
        let server = server_of_socket(session.tmux_socket.as_deref(), &ambient_socket_dir())
            .inspect_err(|e| {
                tracing::warn!("#10101: input-box for {} refused — {e}", session.tmux_name);
            })
            .ok()?;
        let target = TmuxTarget::session(&session.tmux_name).as_target();
        let start = format!("-{INPUT_BOX_PROBE_LINES}");
        let command = [
            "-u",
            "capture-pane",
            "-t",
            &target,
            "-p",
            "-e",
            "-S",
            &start,
        ]
        .map(str::to_string);
        let argv = server_argv(server.as_deref(), command);
        input_box_from(&session.tmux_name, crate::core::tmux::run_tmux_argv(&argv))
    }

    /// Send a command line into a session's pane.
    ///
    /// Why: remote control of a running session. The caller must learn when
    /// the line did not reach the pane: answering "sent" for a line typed into
    /// nothing hid #10101 behind a warning in the daemon log.
    /// What: sends `command` and Enter on the session's own server
    /// ([`session_driver`]). `Err` names why nothing reached the pane: an
    /// unroutable socket, tmux absent, or a failed `send-keys`.
    /// Test: `capture_and_send_reach_the_session_server_10101`,
    /// `an_unroutable_socket_neither_captures_nor_sends_10101`.
    pub fn send_command(session: &Session, command: &str) -> Result<(), String> {
        // #10101: the session's own server; an unroutable socket sends nothing.
        let driver = session_driver(session, "command")?;
        let target = TmuxTarget::session(&session.tmux_name);
        driver.send_line(&target, command).map_err(|e| {
            tracing::warn!("tmux send_line failed for {}: {e}", session.tmux_name);
            format!("tmux send to {} failed: {e}", session.tmux_name)
        })
    }

    /// Kill the tmux session named `tmux_name`, best-effort.
    ///
    /// Why: `DELETE /sessions/{id}` must KILL the owning tmux session, not merely
    /// drop the registry entry — otherwise every delete leaks a live managed (`tm-*`/`tmpm-*`)
    /// session (epic #1452, #1454). The kill is best-effort because the session
    /// may already be gone (the operator killed it by hand, the reaper got it
    /// first, or it never had a tmux host on this box). Failing the HTTP response
    /// on a kill error would surface a confusing 5xx for the common "already
    /// gone" case, so the policy mirrors `stop`/`decommission`: log and move on.
    /// What: discovers tmux and issues a single `kill_session`; any failure
    /// (tmux absent, or the kill itself) is logged to stderr via `tracing` and
    /// swallowed. Logging only — never to stdout, which carries MCP JSON-RPC
    /// framing. Returns nothing: there is no actionable error for the caller.
    /// Test: `kill_best_effort_without_tmux_is_noop` (tmux-absent path) and the
    /// `full_user_cycle` integration test asserts the session is gone after a
    /// DELETE when tmux is available.
    pub fn kill_best_effort(tmux_name: &str) {
        Self::kill_best_effort_on(tmux_name, None);
    }

    /// [`Self::kill_best_effort`] on the server listening on `socket`; `None`
    /// is the default server (#10101).
    ///
    /// What: a socket that names no server in this process's socket directory
    /// is logged and nothing is killed, so a same-named session on the
    /// default server is never torn down in its place.
    /// Test: `a_kill_for_an_unreachable_socket_touches_no_server_10101`.
    pub fn kill_best_effort_on(tmux_name: &str, socket: Option<&Path>) {
        if let Err(e) = Self::kill_on(tmux_name, socket) {
            tracing::warn!("tmux kill for {tmux_name} failed (may already be gone): {e}");
        }
    }

    /// Kill session `tmux_name` on the server listening on `socket`, or say why
    /// it was not killed (#14627).
    ///
    /// What: `Ok` also when this daemon has no tmux at all (no binary, or
    /// access refused, #5784): it then reaches no session it could have
    /// registered.
    ///
    /// # Errors
    ///
    /// The reason, when the socket names no server in this process's socket
    /// directory, the Architect floor refuses the name, or tmux fails. The
    /// session may be gone or still run.
    ///
    /// Test: `delete_of_a_live_row_whose_kill_fails_is_no_success_14627`,
    /// `a_delete_the_host_floor_refuses_is_no_success_14627`.
    pub(crate) fn kill_on(tmux_name: &str, socket: Option<&Path>) -> Result<(), String> {
        let dir = crate::core::tmux_server::ambient_socket_dir();
        let server = crate::core::tmux_server::server_of_socket(socket, &dir)?;
        let Ok(driver) = TmuxDriver::discover() else {
            tracing::info!("tmux unavailable; kill for {tmux_name} skipped");
            return Ok(());
        };
        let driver = match server.as_deref() {
            Some(server) => driver.on_server(server),
            None => driver,
        };
        driver.kill_session(tmux_name).map_err(|e| e.to_string())
    }

    /// List every tmux session on the host, origin-tagged.
    ///
    /// Why: the dashboard offers to adopt external sessions; it needs the full
    /// host list. tmux being absent yields an empty list rather than an error —
    /// "no sessions" is a valid answer.
    /// What: runs `TmuxDriver::list_all_sessions`, returning an empty vec when
    /// tmux is unavailable or the listing fails.
    /// Test: `list_all_without_tmux_is_empty`.
    pub fn list_all() -> Vec<ExternalSession> {
        match TmuxDriver::discover() {
            Ok(driver) => driver.list_all_sessions().unwrap_or_else(|e| {
                tracing::warn!("tmux list_all_sessions failed: {e}");
                Vec::new()
            }),
            Err(_) => {
                tracing::info!("tmux unavailable; tmux session list is empty");
                Vec::new()
            }
        }
    }

    /// Adopt an external tmux session for monitoring.
    ///
    /// Why: trusty-mpm should watch sessions it did not create; adoption is the
    /// non-destructive opt-in.
    /// What: runs `TmuxDriver::adopt_session`. A missing session *or* absent
    /// tmux both map to [`DaemonError::SessionNotFound`] — from the caller's
    /// view "that session is not available here" is the same `404` either way.
    /// Test: `adopt_missing_session_is_not_found`.
    pub fn adopt(name: &str) -> Result<AdoptedSession, DaemonError> {
        let driver = discover_or_session_error(name)?;
        driver.adopt_session(name).map_err(|e| {
            tracing::warn!("tmux adopt {name} failed: {e}");
            DaemonError::SessionNotFound {
                id: name.to_string(),
            }
        })
    }

    /// Spawn a brand-new `claude` session inside a freshly-created tmux host.
    ///
    /// Why: the GUI's "New Session" button needs the daemon to create the
    /// tmux session and start `claude` itself — the CLI is not reachable from
    /// a browser, and re-implementing the launch in the GUI would duplicate
    /// the discover-binary + create-session + send-keys ritual. Co-locating
    /// the spawn flow with the other tmux operations keeps every "talk to
    /// tmux" call routed through [`TmuxService`].
    /// What: refuses a bare-shaped folder inside a checkout (422), then
    /// validates that the `claude` binary is on `PATH` and tmux is
    /// available (each missing precondition maps to
    /// [`DaemonError::Unprocessable`], i.e. HTTP 422 — the request is
    /// well-formed but the daemon cannot honour it on this host), then
    /// creates `tmux_name` rooted at `workdir` (idempotently — `new-session
    /// -A` attaches if a session of that name already exists) and pipes
    /// `claude` into the session's first pane via `send-keys`, carrying the PM
    /// prompt file written just before the session is created (#8286).
    /// Test: `spawn_claude_without_binary_is_unprocessable`,
    /// `spawn_claude_without_tmux_is_unprocessable`, and the handler-level
    /// `spawn_session_without_claude_returns_422` and
    /// `spawn_session_without_tmux_returns_422` integration cases, and
    /// `register_session_bare_shape_in_a_checkout_is_refused`. The
    /// `send_line`-failure rollback (#1456) is covered by
    /// `spawn_claude_rollback_kills_session_on_send_failure` (real-tmux,
    /// `#[ignore]`).
    pub fn spawn_claude(tmux_name: &str, workdir: &Path) -> Result<(), DaemonError> {
        crate::core::harness_root::refuse_bare_shape_in_a_checkout(workdir)
            .map_err(|e| DaemonError::Unprocessable(e.to_string()))?;
        // Verify `claude` is installed first so a missing binary fails fast
        // *before* any tmux state is created — otherwise an operator would be
        // left with an empty tmux session and no helpful error.
        if which_claude().is_none() {
            return Err(DaemonError::Unprocessable(
                "claude binary not found on PATH".to_string(),
            ));
        }

        let driver = TmuxDriver::discover()
            .map_err(|e| DaemonError::Unprocessable(format!("tmux unavailable for spawn: {e}")))?;

        // #8286: a GUI session is a PM session, so it starts with the PM prompt
        // file. Written before the tmux host exists, so a refusal leaves no
        // session behind and the caller registers nothing.
        let (line, profile) =
            crate::daemon::spawn_command::gui_spawn_line(workdir, &std::env::temp_dir())
                .map_err(|e| DaemonError::Internal(format!("{e:#}")))?;

        let root = crate::runtime::architect_bind::home_root();
        Self::start_gui_claude(&driver, tmux_name, workdir, &line, profile, root.as_deref())
    }

    /// Create `tmux_name` on `driver`, type the GUI `line` and bind an
    /// Architect it started, under `root` (`~/.trusty-mpm`).
    ///
    /// Why (#11270): a GUI Architect typed into a running session, or left
    /// unbound, ran as the Architect with no launch record.
    /// What: a session already running refuses an Architect
    /// ([`crate::runtime::architect_bind::refuse_reused`]) before anything is
    /// created or typed. An Architect session is created exclusively, so a
    /// session someone else made after the probe refuses rather than attaches;
    /// a PM keeps the `-A` create. A failed send kills the session (#1456).
    /// Then [`Self::bind_gui_spawn`].
    /// Test: `a_gui_architect_spawn_into_a_running_session_types_nothing_11270`,
    /// `a_gui_architect_spawn_creates_exclusively_and_an_unbound_one_is_killed_11270`.
    pub(crate) fn start_gui_claude(
        driver: &TmuxDriver,
        tmux_name: &str,
        workdir: &Path,
        line: &str,
        profile: crate::core::session_profile::SessionProfile,
        root: Option<&Path>,
    ) -> Result<(), DaemonError> {
        use crate::runtime::architect_bind::refuse_reused;
        // #8878: `-A` below attaches to a session already of this name; only a
        // `claude` this spawn started in a session it created is bound.
        let already_running = driver.pane_id(tmux_name).is_some();
        // #11270: an Architect typed into a running session cannot be bound;
        // refused before the create, so the GUI shows the remedy.
        if already_running {
            refuse_reused(profile.is_architect(), tmux_name).map_err(DaemonError::Unprocessable)?;
        }
        let workdir_str = workdir.to_string_lossy().into_owned();
        let failed = |e: crate::core::Error| {
            DaemonError::Internal(format!("tmux new-session for {tmux_name} failed: {e}"))
        };
        if profile.is_architect() {
            // #11270: never attach an Architect launch to a session it did not make.
            match driver.create_session_exclusive(tmux_name, Some(&workdir_str)) {
                Ok(crate::daemon::tmux::ExclusiveCreate::Created) => {}
                Ok(crate::daemon::tmux::ExclusiveCreate::NameTaken) => {
                    let why = refuse_reused(true, tmux_name).err().unwrap_or_default();
                    return Err(DaemonError::Unprocessable(why));
                }
                Err(e) => return Err(failed(e)),
            }
        } else {
            driver
                .create_session(tmux_name, Some(&workdir_str))
                .map_err(failed)?;
        }

        // Start `claude` in the new session's first pane. A failure here is
        // not the request's fault — the tmux host was created — so we surface
        // it as an internal error rather than 422. But first ROLL BACK: the
        // tmux session was already created above, so a `send_line` failure here
        // would orphan a live managed (`tm-*`/`tmpm-*`) host with no record and no owner (the
        // exact leak epic #1452 is closing — #1456). Reap the just-created
        // session best-effort BEFORE propagating the original error, so the
        // orphan never accumulates. The kill is best-effort/logged (the session
        // may already be gone); the original `send_line` error still propagates
        // to the caller — the rollback never masks it.
        let target = TmuxTarget::session(tmux_name);
        if let Err(e) = driver.send_line(&target, line) {
            let _ = driver.kill_session(tmux_name);
            return Err(DaemonError::Internal(format!(
                "failed to launch claude in {tmux_name}: {e}"
            )));
        }
        Self::bind_gui_spawn(driver, tmux_name, workdir, profile, already_running, root)
    }

    /// Bind an Architect `claude` the GUI spawn started (#8878).
    ///
    /// Why: a GUI-spawned Architect (#10459) wrote no launch record, so the
    /// floor refused its anchor writes.
    /// What: for a session this spawn created,
    /// [`crate::runtime::architect_bind::bind_profile`] under `root`, finding
    /// the `claude` under the session's pane shell on `driver`'s server; a
    /// session that was already running holds no Architect launch (refused in
    /// [`Self::start_gui_claude`], #11270) and binds nothing. #11270: not bound
    /// kills the session, logs at ERROR and is an error response
    /// ([`crate::runtime::architect_bind::require_bound`]).
    /// Test: `every_architect_spawn_site_binds_8878`,
    /// `a_gui_architect_spawn_creates_exclusively_and_an_unbound_one_is_killed_11270`.
    fn bind_gui_spawn(
        driver: &TmuxDriver,
        tmux_name: &str,
        workdir: &Path,
        profile: crate::core::session_profile::SessionProfile,
        already_running: bool,
        root: Option<&Path>,
    ) -> Result<(), DaemonError> {
        use crate::runtime::architect_bind::{bind_profile, find_claude_with, require_bound};
        if already_running {
            return Ok(()); // #11270: a non-Architect launch; nothing to bind.
        }
        let binding = bind_profile(root, profile.is_architect(), workdir, tmux_name, || {
            find_claude_with(|| driver.pane_pid(&driver.pane_id(tmux_name)?).ok())
        });
        let stop = || driver.kill_session(tmux_name).map_err(|e| e.to_string());
        require_bound(binding, tmux_name, stop)
            .map(drop)
            .map_err(|why| {
                tracing::error!("{why}");
                DaemonError::Internal(why)
            })
    }

    /// Snapshot a session's pane output.
    ///
    /// Why: the dashboard inspects any session without attaching to it.
    /// What: runs `TmuxDriver::monitor_session` for the last `lines` pane lines.
    /// A missing session *or* absent tmux both map to
    /// [`DaemonError::SessionNotFound`] (a uniform `404` for "not available").
    /// Test: `snapshot_missing_session_is_not_found`.
    pub fn snapshot(name: &str, lines: u32) -> Result<SessionSnapshot, DaemonError> {
        let driver = discover_or_session_error(name)?;
        let socket_dir = crate::core::tmux_server::ambient_socket_dir();
        snapshot_on_any_server(&driver, &socket_dir, name, lines).map_err(|e| {
            tracing::warn!("tmux snapshot for {name} failed: {e}");
            DaemonError::SessionNotFound {
                id: name.to_string(),
            }
        })
    }
}

/// Snapshot `name` on the one tmux server that holds it: the default server
/// or a live workspace server (`core::tmux_server`, #8928 step 4).
///
/// What: every server is asked. One holder answers its snapshot. #10101: a
/// name held by two servers is refused, so a same-named session on another
/// server never stands in for the one the caller meant. No holder returns
/// the default server's error. A socket directory that cannot be read is
/// logged and adds no servers. Each workspace server is asked through
/// [`crate::core::tmux_server::bounded_probe`]; one that does not answer in
/// time refuses the snapshot.
/// Test: `a_snapshot_finds_a_session_on_a_workspace_server`,
/// `a_name_on_two_servers_is_refused`,
/// `a_hung_workspace_server_bounds_the_snapshot`.
pub(crate) fn snapshot_on_any_server(
    driver: &TmuxDriver,
    socket_dir: &Path,
    name: &str,
    lines: u32,
) -> crate::core::Result<SessionSnapshot> {
    let servers =
        crate::core::tmux_server::live_workspace_servers(socket_dir).unwrap_or_else(|e| {
            tracing::warn!(
                "#8928: cannot list workspace tmux servers in {}: {e}",
                socket_dir.display()
            );
            Vec::new()
        });
    let (mut holders, default_err) = match driver.monitor_session(name, lines) {
        Ok(snapshot) => (vec![("the default server".to_owned(), snapshot)], None),
        Err(e) => (Vec::new(), Some(e)),
    };
    for server in &servers {
        // See #10101: bounded, one in flight per server; a server that does
        // not answer in time leaves the holder unknown, so nothing is picked.
        let named = driver.on_server(server);
        let wanted = name.to_owned();
        let key = crate::core::tmux_server::server_socket_path(socket_dir, server);
        match crate::core::tmux_server::bounded_probe(
            &key,
            crate::core::tmux_server::PROBE_BUDGET,
            move || named.monitor_session(&wanted, lines).ok(),
        ) {
            Some(Some(snapshot)) => holders.push((format!("server {server}"), snapshot)),
            Some(None) => {}
            None => {
                return Err(crate::core::Error::Protocol(format!(
                    "tmux server {server} did not answer in time; the holder of {name} is unknown"
                )));
            }
        }
    }
    match holders.len() {
        0 => Err(default_err.unwrap_or_else(|| {
            crate::core::Error::Protocol(format!("no tmux server holds session {name}"))
        })),
        1 => Ok(holders.remove(0).1),
        _ => {
            // See #10101: two servers, two sessions; never pick one.
            let on: Vec<String> = holders.into_iter().map(|(server, _)| server).collect();
            Err(crate::core::Error::Protocol(format!(
                "tmux session {name} is on more than one server ({}); refusing to pick one",
                on.join(", ")
            )))
        }
    }
}

/// The driver on the one tmux server holding session `name`: the default
/// server or a live workspace server (#10101).
///
/// Why: `tm attach` names a session, not a record, so it cannot read a stored
/// socket; it must still never reach a same-named session on the wrong server.
/// What: the default server when it alone holds `name`, or when no server
/// does (its own "no session" error then reaches the caller); the one
/// workspace server that holds it otherwise. Each workspace server is listed
/// through [`crate::core::tmux_server::bounded_probe`]: within the probe
/// budget, and not at all while an earlier listing of it is still blocked.
///
/// # Errors
///
/// Two or more servers hold `name`, or a server cannot be listed in time:
/// the holder is unknown and no server is picked.
///
/// Test: `a_by_name_call_reaches_the_server_that_holds_the_session`,
/// `a_by_name_call_refuses_a_name_on_two_servers`,
/// `a_hung_workspace_server_holds_one_probe_and_refuses_the_call`.
pub fn holder_of(driver: &TmuxDriver, socket_dir: &Path, name: &str) -> Result<TmuxDriver, String> {
    use crate::core::tmux_server::{PROBE_BUDGET, bounded_probe, server_socket_path};
    let servers = crate::core::tmux_server::live_workspace_servers(socket_dir)
        .map_err(|e| format!("cannot list workspace tmux servers: {e}"))?;
    let holds = |d: &TmuxDriver| -> Result<bool, String> {
        let wanted = name.to_owned();
        let listing = d.clone();
        let list = move || {
            listing
                .list_sessions()
                .map(|all| all.iter().any(|s| s.name == wanted))
                .map_err(|e| e.to_string())
        };
        match d.server() {
            None => list(),
            // See #10101: a hung workspace server refuses, never blocks.
            Some(server) => {
                bounded_probe(&server_socket_path(socket_dir, server), PROBE_BUDGET, list)
                    .unwrap_or_else(|| Err(format!("tmux server {server} did not answer in time")))
            }
        }
    };
    let mut holders = Vec::new();
    if holds(driver)? {
        holders.push(driver.clone());
    }
    for server in servers {
        let named = driver.on_server(&server);
        if holds(&named)? {
            holders.push(named);
        }
    }
    match holders.len() {
        0 => Ok(driver.clone()),
        1 => Ok(holders.remove(0)),
        n => Err(format!(
            "tmux session {name} is on {n} servers; refusing to pick one"
        )),
    }
}

/// Resolve the `claude` binary on `PATH`.
///
/// Why: the spawn-mode `POST /sessions` flow must refuse with a clean HTTP
/// 422 when the user's host lacks Claude Code, rather than create a tmux
/// session and silently fail on `send-keys`. The check is also the single
/// place tests can override (via [`set_claude_lookup_override`]) without
/// setting up a real `claude` binary.
/// What: returns `Some(path)` when `which claude` succeeds with a non-empty
/// path; `None` otherwise. Test override consults a process-wide static.
/// Test: `spawn_claude_without_binary_is_unprocessable`.
fn which_claude() -> Option<String> {
    #[cfg(test)]
    if let Some(override_value) = claude_lookup_override() {
        return override_value;
    }
    let output = Command::new("which").arg("claude").output().ok()?;
    if !output.status.success() {
        return None;
    }
    let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if path.is_empty() { None } else { Some(path) }
}

/// Process-wide serialization + override for [`which_claude`], `cfg(test)`.
///
/// Why: spawn-mode tests must be deterministic regardless of whether
/// `claude` is installed on the test host. They also share a single
/// process-wide override slot, so two concurrent spawn-mode tests would race
/// — one's `set` overwrites the other. The override here is wrapped in a
/// `Mutex` that doubles as a serialization gate: each test takes the guard
/// for the *duration of the test body*, and the guard holds the lock the
/// whole time. The `which_claude` lookup then reads through a separate
/// `RwLock` so it does not deadlock against the guard's exclusive hold.
/// What: a `MUTEX` that orders concurrent spawn-mode tests, plus an
/// `OVERRIDE` cell carrying the forced lookup value.
/// Test: this *is* the test scaffolding; spawn-mode tests rely on it.
#[cfg(test)]
static CLAUDE_TEST_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
static CLAUDE_OVERRIDE: std::sync::RwLock<Option<Option<String>>> = std::sync::RwLock::new(None);

/// Read the current claude lookup override.
///
/// Why: `which_claude` consults this under `cfg(test)` so handler-level tests
/// in sibling modules can force the spawn-mode outcome without touching
/// `PATH`. A separate `RwLock` keeps the read path from contending against
/// the test-serialisation mutex held by [`set_claude_lookup_override`].
/// What: returns the current override, or `None` when no test has set one.
/// Test: covered by `spawn_claude_without_binary_is_unprocessable` and the
/// spawn-mode tests in `api_tests.rs`.
#[cfg(test)]
pub(crate) fn claude_lookup_override() -> Option<Option<String>> {
    CLAUDE_OVERRIDE.read().ok().and_then(|g| g.clone())
}

/// RAII override guard that holds the test-serialisation mutex and clears
/// the override on drop.
///
/// Why: holding the mutex across the test body prevents two concurrent
/// spawn-mode tests from clobbering each other's override; clearing on drop
/// restores the default for any subsequent (non-spawn-mode) test that runs
/// after the lock is released.
/// What: the guard owns a `MutexGuard<'static, ()>` for the lifetime of one
/// test; dropping it releases the lock and zeroes the override.
/// Test: every spawn-mode test relies on this.
#[cfg(test)]
pub(crate) struct ClaudeOverrideGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
}

#[cfg(test)]
impl Drop for ClaudeOverrideGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = CLAUDE_OVERRIDE.write() {
            *guard = None;
        }
    }
}

/// Install a `claude` lookup override for the duration of one test.
///
/// Why: see [`CLAUDE_TEST_MUTEX`] — tests need deterministic outcomes
/// independent of host state, plus serialisation so concurrent tests do not
/// race on the shared override slot.
/// What: acquires the test mutex (poisoned locks recover by re-extracting
/// the guard) and writes `value` into the override; subsequent
/// `which_claude` calls short-circuit until the guard drops.
/// Test: every spawn-mode test in this module and `api_tests.rs` consumes
/// this helper.
#[cfg(test)]
pub(crate) fn set_claude_lookup_override(value: Option<Option<String>>) -> ClaudeOverrideGuard {
    let lock = match CLAUDE_TEST_MUTEX.lock() {
        Ok(g) => g,
        // A poisoned mutex only happens if a previous test panicked while
        // holding it; the override state is well-defined regardless, so
        // recover by taking the guard out of the poisoned wrapper.
        Err(poisoned) => poisoned.into_inner(),
    };
    if let Ok(mut guard) = CLAUDE_OVERRIDE.write() {
        *guard = value;
    }
    ClaudeOverrideGuard { _lock: lock }
}

#[cfg(test)]
mod tests {
    use super::*;
    // #6736: the test below pins `$HOME` and must also hold the gate's opt-in still.
    use crate::core::host_state_gate::ALLOW_HOST_STATE_ENV;
    use crate::core::session::{ControlModel, SessionId};

    #[test]
    fn capture_without_tmux_is_empty() {
        // tmux is generally absent in CI; capture must degrade to "" not panic.
        let session = Session::new(SessionId::new(), "/tmp/p", ControlModel::Tmux, None);
        let _ = TmuxService::capture(&session, 10);
    }

    /// A process `Output` with exit status `code`.
    fn output(code: i32, stdout: &str, stderr: &str) -> std::process::Output {
        use std::os::unix::process::ExitStatusExt;
        std::process::Output {
            status: std::process::ExitStatus::from_raw(code << 8),
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.as_bytes().to_vec(),
        }
    }

    /// Why (#8407): the route must report a dim suggestion as a suggestion.
    /// Test: itself.
    #[test]
    fn input_box_from_reads_a_suggestion() {
        use crate::core::input_box::InputBox;
        let capture = "────\n❯ \u{1b}[2myes to both, go ahead\u{1b}[22m\n────\n";
        assert_eq!(
            input_box_from("s", Ok(output(0, capture, ""))),
            Some(InputBox::Suggestion)
        );
    }

    /// Why (#8407): the error arms. A capture that failed to spawn or exited
    /// non-zero knows nothing about the box, so it is unknown — never `empty`,
    /// which would invite a caller to overwrite a draft.
    /// Test: itself.
    #[test]
    fn input_box_from_a_failed_capture_is_unknown() {
        let refused = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "refused");
        assert_eq!(input_box_from("s", Err(refused)), None);
        let missing = output(1, "", "can't find session: s");
        assert_eq!(input_box_from("s", Ok(missing)), None);
        // Exit 0 with output carrying no prompt line is unknown too.
        assert_eq!(input_box_from("s", Ok(output(0, "$ \n", ""))), None);
    }

    #[test]
    fn kill_best_effort_is_noop_for_unknown_session() {
        // Killing a session that does not exist (or with tmux absent in CI) must
        // be a silent no-op, never a panic — the DELETE handler relies on this
        // to never fail the HTTP response on a best-effort tmux kill (#1454).
        TmuxService::kill_best_effort("tmpm-definitely-no-such-session-xyz");
    }

    /// #10101: a stored socket outside this process's socket directory kills
    /// nothing; one inside it kills only on that server.
    /// Test: itself.
    #[serial_test::serial]
    #[tokio::test]
    async fn a_kill_for_an_unreachable_socket_touches_no_server_10101() {
        let dir = tempfile::tempdir().expect("tempdir");
        let log = dir.path().join("argv.log");
        let bin = dir.path().join("fake-tmux");
        let script = format!("#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n", log.display());
        trusty_common::exec_stub::write_executable(&bin, script).expect("fake tmux");
        let elsewhere = dir.path().join("tm-ws-proj-abc");
        let own = crate::core::tmux_server::ambient_socket_dir().join("tm-ws-proj-abc");
        crate::core::tmux::with_tmux_binary(bin, async {
            TmuxService::kill_best_effort_on("tm-proj", Some(&elsewhere));
            assert!(
                !log.exists(),
                "a socket elsewhere must reach no tmux server"
            );
            TmuxService::kill_best_effort_on("tm-proj", Some(&own));
        })
        .await;
        let lines = std::fs::read_to_string(&log).expect("the own-server kill ran");
        assert!(
            lines.lines().all(|l| l.starts_with("-L tm-ws-proj-abc "))
                && lines.contains("kill-session"),
            "{lines}"
        );
    }

    #[test]
    fn list_all_without_tmux_is_empty() {
        // The listing must always return a vec (possibly empty), never error.
        let _ = TmuxService::list_all();
    }

    #[test]
    fn adopt_missing_session_is_not_found() {
        // Adopting a non-existent session (or with tmux absent) is an error,
        // not a panic.
        let result = TmuxService::adopt("tmpm-definitely-no-such-session-xyz");
        assert!(result.is_err());
    }

    #[test]
    fn snapshot_missing_session_is_not_found() {
        let result = TmuxService::snapshot("no-such-session-xyz", 10);
        assert!(result.is_err());
    }

    #[test]
    fn spawn_claude_without_binary_is_unprocessable() {
        // Force the `claude` lookup to fail; `spawn_claude` must short-circuit
        // with `Unprocessable` (HTTP 422) before any tmux work happens.
        let _guard = set_claude_lookup_override(Some(None));
        let result = TmuxService::spawn_claude("tmpm-test-no-bin", Path::new("/tmp"));
        match result {
            Err(DaemonError::Unprocessable(msg)) => {
                assert!(
                    msg.contains("claude binary"),
                    "message should name the missing binary: {msg}"
                );
            }
            other => panic!("expected Unprocessable, got {other:?}"),
        }
    }

    /// RAII guard that force-kills a tmux session on drop so a failed assertion
    /// in a real-tmux test never leaks a managed (`tm-*`/`tmpm-*`) host.
    ///
    /// Why: the rollback test below creates a real tmux session; if an
    /// assertion panics before the test reaps it, the session would leak —
    /// exactly the orphan the fix exists to prevent. This guard guarantees
    /// cleanup on every exit path (return, panic) regardless of test outcome.
    /// What: holds a session name and best-effort kills it on drop via the
    /// same `kill_session` path the daemon uses; never panics in `Drop`.
    /// Test: this is test scaffolding for
    /// `spawn_claude_rollback_kills_session_on_send_failure`.
    struct KillOnDrop(String);
    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            if let Ok(driver) = TmuxDriver::discover() {
                let _ = driver.kill_session(&self.0);
            }
        }
    }

    /// Probe whether a tmux session of the given name currently exists.
    ///
    /// Why: the rollback assertion must confirm the session is GONE after the
    /// rollback kill; `list_all` is the discovery surface already used by the
    /// daemon, so reusing it keeps the test honest about real host state.
    /// What: returns true iff a session named `name` appears in the host's
    /// current tmux session list.
    /// Test: used by `spawn_claude_rollback_kills_session_on_send_failure`.
    fn tmux_session_exists(name: &str) -> bool {
        match TmuxDriver::discover() {
            Ok(driver) => driver
                .list_all_sessions()
                .map(|sessions| sessions.iter().any(|s| s.name == name))
                .unwrap_or(false),
            Err(_) => false,
        }
    }

    /// On a `send_line` failure after the tmux host is created, `spawn_claude`
    /// must leave NO orphaned tmux session behind (#1456).
    ///
    /// Why: the bug was that `spawn_claude` created the tmux session, then a
    /// `send_line` failure returned 500 without reaping the session — leaking a
    /// live managed (`tm-*`/`tmpm-*`) host (the exact leak class epic #1452 closes). This test
    /// reproduces the post-create rollback the fix performs against REAL tmux
    /// and asserts the session is gone afterward.
    /// What: forces the `claude` lookup positive (so spawn passes its
    /// preconditions), creates a real session via the same driver call
    /// `spawn_claude` makes, then drives the rollback path (`kill_best_effort`,
    /// the helper the fix invokes on `send_line` failure) and asserts the
    /// session no longer exists. A `KillOnDrop` guard guarantees the test never
    /// leaks even if an assertion fails. `#[ignore]` because it needs a real
    /// tmux host; run with `cargo test -p trusty-mpm -- --include-ignored`.
    /// Test: this function IS the test.
    ///
    /// #6542: every `TmuxDriver::discover` here, the rollback's included,
    /// resolves a `PrivateTmuxServer` shim through a `with_tmux_binary` scope,
    /// so the session never lands on the operator's server. `#[serial]` keeps
    /// it off the `#[serial]` `scratch_home` tests, whose repointed `$HOME`
    /// makes the #5784 gate refuse tmux mid-run.
    #[test]
    #[ignore = "requires a real tmux host; run with --include-ignored"]
    #[serial_test::serial]
    fn spawn_claude_rollback_kills_session_on_send_failure() {
        if !TmuxDriver::is_available() {
            eprintln!("tmux unavailable; skipping real-tmux rollback test");
            return;
        }
        let tmux_bin = crate::core::tmux::resolve_tmux_binary_or_bare();
        let server =
            crate::test_support::tmux_session::PrivateTmuxServer::new(&tmux_bin, "rollback");
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime");
        rt.block_on(crate::core::tmux::with_tmux_binary(
            server.shim_bin().into(),
            async { rollback_on_private_server() },
        ));
    }

    /// The body of `spawn_claude_rollback_kills_session_on_send_failure`, run
    /// inside its private-server scope.
    fn rollback_on_private_server() {
        let driver = TmuxDriver::discover().expect("tmux available");
        let name = format!("tmpm-rollback-test-{}", std::process::id());

        // Arm cleanup BEFORE creating the session so a panic anywhere below
        // (including in create) cannot leak the host.
        let _cleanup = KillOnDrop(name.clone());

        // Reproduce spawn_claude's first step: create the tmux host.
        driver
            .create_session(&name, Some("/tmp"))
            .expect("create_session should succeed on a real tmux host");
        assert!(
            tmux_session_exists(&name),
            "precondition: the session must exist right after create_session"
        );

        // Drive the rollback path the fix takes on a post-create failure: the
        // best-effort kill that reaps the just-created host. (We exercise the
        // rollback directly because `send_line` cannot be forced to fail
        // against a valid session without a test seam into TmuxDriver.)
        TmuxService::kill_best_effort(&name);

        assert!(
            !tmux_session_exists(&name),
            "after rollback the orphaned tmux session must be gone (#1456)"
        );
    }

    /// RAII guard restoring `$HOME` and the host-state opt-in on drop.
    ///
    /// Why: [`scratch_home`] moves both process-wide, and a test that left
    /// either moved would hand the next test the very straddle #6736 is about.
    /// What: remembers the prior values and puts them back on drop, including
    /// on a panic-driven unwind; an absent variable is restored as absent.
    /// Test: scaffolding for
    /// `spawn_claude_without_tmux_is_unprocessable_when_tmux_missing`.
    struct HostEnvGuard {
        home: Option<std::ffi::OsString>,
        opt_in: Option<std::ffi::OsString>,
    }

    impl Drop for HostEnvGuard {
        fn drop(&mut self) {
            // SAFETY: every caller of `scratch_home` is `#[serial_test::serial]`,
            // so no other test thread races this restore.
            unsafe {
                match self.home.take() {
                    Some(v) => std::env::set_var("HOME", v),
                    None => std::env::remove_var("HOME"),
                }
                match self.opt_in.take() {
                    Some(v) => std::env::set_var(ALLOW_HOST_STATE_ENV, v),
                    None => std::env::remove_var(ALLOW_HOST_STATE_ENV),
                }
            }
        }
    }

    /// Pin `$HOME` at a fresh tempdir and clear the host-state opt-in.
    ///
    /// Why: the #5784 gate re-reads `$HOME` and `TRUSTY_MPM_ALLOW_HOST_STATE` on
    /// EVERY call, so a test that needs one verdict for a whole call chain has
    /// to hold both still. A tempdir can never be this uid's password-database
    /// home, so the gate classifies it scratch and refuses — the same verdict on
    /// every host, whether or not tmux is installed.
    /// What: returns the `TempDir` (which the caller must keep bound — dropping
    /// it removes the directory `$HOME` names) and the restore guard.
    /// Test: scaffolding for
    /// `spawn_claude_without_tmux_is_unprocessable_when_tmux_missing`.
    fn scratch_home() -> (tempfile::TempDir, HostEnvGuard) {
        let home = tempfile::tempdir().expect("temp dir for a pinned $HOME");
        let guard = HostEnvGuard {
            home: std::env::var_os("HOME"),
            opt_in: std::env::var_os(ALLOW_HOST_STATE_ENV),
        };
        // SAFETY: caller is `#[serial_test::serial]`.
        unsafe {
            std::env::set_var("HOME", home.path());
            std::env::remove_var(ALLOW_HOST_STATE_ENV);
        }
        (home, guard)
    }

    /// A host `spawn_claude` cannot reach tmux on answers 422, never 500.
    ///
    /// Why serial and a pinned `$HOME` (#6736): `spawn_claude` consults the
    /// #5784 host-state gate twice — once in `TmuxDriver::discover`, again
    /// inside `create_session` — and the gate re-reads `$HOME` on each call. A
    /// sibling test moving `$HOME` process-wide between those two reads let
    /// discover succeed against the operator's real home while the spawn was
    /// refused against the sibling's tempdir, so the call returned
    /// `Internal("tmux session creation refused: …")` while this test's own
    /// `TmuxDriver::is_available()` probe — a THIRD read — answered false. Same
    /// class as #6711, and it failed 5 of 5 runs beside `parity_doctor` at
    /// `--test-threads=8`. Pinning `$HOME` at a tempdir makes the gate refuse at
    /// the FIRST read on every host, so the outcome depends on neither sibling
    /// order nor whether tmux is installed, and the host-branch probe is gone
    /// with it. The pin is what holds under nextest, where every test gets its
    /// own process and `#[serial]` orders nothing (#4162); `#[serial]` is what
    /// holds under `cargo test`, where the `$HOME`-moving siblings share this
    /// process. Nothing cross-process is shared — the refusal lands before any
    /// tmux session is created — so `#[file_serial]` is not needed.
    /// Test: this function IS the test.
    #[serial_test::serial]
    #[test]
    fn spawn_claude_without_tmux_is_unprocessable_when_tmux_missing() {
        // #6736: pinned BEFORE the spawn, and held across both of its gate reads.
        let (_home, _home_guard) = scratch_home();
        let _guard = set_claude_lookup_override(Some(Some("/fake/claude".into())));
        let result = TmuxService::spawn_claude("tmpm-test-no-tmux", Path::new("/tmp"));
        match result {
            Err(DaemonError::Unprocessable(msg)) => assert!(
                msg.contains("tmux unavailable for spawn"),
                "the 422 must name the unreachable tmux: {msg}"
            ),
            other => panic!("expected Unprocessable on an unreachable-tmux host, got {other:?}"),
        }
    }
}

// #8928 step 4: the snapshot across workspace servers, against live tmux.
#[cfg(test)]
#[path = "tmux_service_8928_tests.rs"]
mod workspace_server_tests;

// #10101: by-name calls reach the server that holds the session (fake tmux).
#[cfg(test)]
#[path = "tmux_service_holder_tests.rs"]
mod holder_tests;

// #10101: capture, input box and sends route by the stored socket (fake tmux).
#[cfg(test)]
#[path = "tmux_service_routing_tests.rs"]
mod routing_tests;

// #11270: the GUI Architect spawn refuses, creates exclusively and binds or stops.
#[cfg(test)]
#[path = "tmux_service_11270_tests.rs"]
mod architect_spawn_tests;
