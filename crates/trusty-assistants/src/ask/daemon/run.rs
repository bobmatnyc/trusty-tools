//! `ta ask-daemon <id>`: one instance's daemon process (#11650).
//!
//! Why/What: see the parent module. This file is the process glue — stdout
//! readiness, the stdin lease, signals, logging — around [`super::bind`] and
//! [`super::BoundDaemon::serve`].
//! Test: `tests/ask_daemon.rs` drives it as a real process.

use std::io::Write as _;
use std::os::fd::AsRawFd as _;
use std::sync::Arc;

use tokio::signal::unix::{SignalKind, signal};

use super::{
    AskDaemonError, BUSY_LINE, Bound, EngineFactory, READY_LINE, ServeExit, ServeOptions, data_dir,
    instance_socket_in, resolve_home,
};
use crate::ask::{AskEngine, SharedMcp};
use crate::operations::knowledge_pipeline::indexing::at_start;

// #12655: MCP startup runs before `ready`, so it must fit the client's wait.
const _: () =
    assert!(trusty_code::mcp::spawn::HANDSHAKE_TIMEOUT.as_secs() < super::START_BUDGET.as_secs());

/// Exit status of a daemon that was signalled (or lost its listener).
///
/// Why: #13116 — the LaunchAgent restarts a daemon only on a non-zero exit
/// (`KeepAlive {SuccessfulExit=false}`), so a signalled daemon must not exit
/// 0. 143 is the shell's `128 + SIGTERM`; SIGINT shares it.
pub const EXIT_SIGNALLED: i32 = 143;

/// Exit status of a daemon that refused an unreadable or corrupt stop marker.
///
/// Why: #13116 — only a recorded stop may end the launchd job; a marker that
/// cannot be read refuses (fail closed) but exits 1, so launchd retries every
/// `ThrottleInterval` until the marker is fixed or removed.
pub const EXIT_MARKER_UNREADABLE: i32 = 1;

/// Why [`run_daemon`] returned `Ok`, and the exit status each earns.
///
/// Why: #13116 — "ended for any reason but a recorded stop comes back under
/// launchd". Only a stop, an idle release or a busy bind end the job for good.
/// What: [`DaemonExit::exit_code`] maps an outcome to the process status.
/// Test: `the_exit_code_keeps_only_stop_idle_and_busy_terminal`,
/// `a_signalled_daemon_exits_143` (`tests/ask_daemon.rs`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DaemonExit {
    /// Released by its spawner with nothing in flight.
    Idle,
    /// Another daemon already serves the instance.
    Busy,
    /// The instance is stopped (R11); nothing was bound or served.
    Stopped,
    /// The stop marker cannot be read or parsed: refused, nothing bound, but
    /// not a recorded stop (#13116).
    StopMarkerUnreadable,
    /// SIGTERM, SIGINT or a lost listener ended the serve.
    Shutdown,
}

impl DaemonExit {
    /// The process exit status: 0 for every terminal outcome,
    /// [`EXIT_MARKER_UNREADABLE`] for an unreadable marker, otherwise
    /// [`EXIT_SIGNALLED`].
    #[must_use]
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::Idle | Self::Busy | Self::Stopped => 0,
            Self::StopMarkerUnreadable => EXIT_MARKER_UNREADABLE,
            Self::Shutdown => EXIT_SIGNALLED,
        }
    }
}

/// The error `ta ask-daemon` returns for a non-zero [`DaemonExit`], so
/// `run_to_completion` can exit with `.0` after the runtime shutdown.
#[derive(Debug, thiserror::Error)]
#[error("ask daemon ended with exit status {0}")]
pub struct DaemonExitCode(pub i32);

/// Run the ask daemon for `raw_id` until it is idle or signalled.
///
/// Why: the process the `ta ask` client starts on demand.
/// What, in order: refuse an unknown instance, then a stopped one (#13116:
/// the refusal is logged to stderr, the instance log when spawned, and the
/// daemon returns [`DaemonExit::Stopped`], exit 0, so launchd leaves it down, or
/// [`DaemonExit::StopMarkerUnreadable`], exit 1, when the marker is corrupt;
/// #12453 made it an error before the bind); refuse an engine that cannot be
/// built, such as one on an undefined declared AWS profile (#14745: an error
/// before the bind, so exit 1); install SIGTERM/SIGINT
/// handlers; bind the instance socket ([`super::bind`]). `busy` on stdout
/// means another daemon serves it, and this one exits 0. Otherwise start the
/// MCP servers every ask shares (#12655; each is bounded by the 10 s
/// handshake, inside the client's 15 s start budget), print `ready`, point
/// stdout at `/dev/null`, start the document index check (#13766), and serve.
/// The spawner holds the daemon's stdin; its EOF is the release the idle exit waits for, so a
/// daemon run by hand from a terminal stays until that terminal closes stdin
/// or sends a signal; a signal returns [`DaemonExit::Shutdown`] (#13116).
/// Lifecycle lines go to stderr, the instance log when spawned. A bind
/// failure is an error before `ready`, which the client reports with the log
/// path. Before any of it, a valid id arms the log rotation (#12745), so a
/// start that fails still bounds the log.
/// Test: `ask_starts_the_daemon_on_demand_and_it_exits_idle`,
/// `a_second_ask_reuses_the_running_daemon`, `stopped_stays_stopped`,
/// `a_signalled_daemon_exits_143`, `a_busy_or_idle_daemon_exits_0`,
/// `a_declared_aws_profile_that_is_not_defined_fails_the_start`,
/// `a_daemon_start_rotates_an_oversized_launchd_log` (`tests/ask_daemon.rs`);
/// the shared MCP set is `engines_sharing_the_set_spawn_each_server_once`.
pub async fn run_daemon(raw_id: &str) -> Result<DaemonExit, AskDaemonError> {
    init_tracing();
    // #12745: first, so a start that fails under KeepAlive cannot grow the log.
    // The watcher lives until this function returns, then stops its ticker.
    let _rotation = crate::assistants::AssistantInstanceId::new(raw_id)
        .ok()
        .and_then(|id| super::log_rotation::arm(&id));
    let home = resolve_home(None, raw_id)?;
    if let Some(reason) = crate::lifecycle::refusal(&home) {
        // #13116: a recorded stop exits 0 so launchd keeps it down; an
        // unreadable marker refuses the same way but exits 1 so launchd
        // retries. The reason stays on stderr and nothing is bound.
        log_line(&reason);
        return Ok(if crate::lifecycle::stop_is_recorded(&home) {
            DaemonExit::Stopped
        } else {
            DaemonExit::StopMarkerUnreadable
        });
    }
    let id = home.id().to_string();
    // #14745: an engine that cannot be built fails the start before the bind,
    // exit 1, so launchd retries; it never serves asks that all fail.
    crate::ask::declared_aws::check_at_start(&home).map_err(|e| AskDaemonError::EngineStart {
        id: id.clone(),
        reason: e.to_string(),
    })?;
    let socket = instance_socket_in(&data_dir()?, home.id());
    let health_socket = match trusty_agents_common::health::agents_socket() {
        Ok(path) => Some(path),
        Err(e) => {
            tracing::warn!(error = %e, "agents.health socket unresolved; not served");
            None
        }
    };
    let mut term =
        signal(SignalKind::terminate()).map_err(AskDaemonError::io("install SIGTERM"))?;
    let mut int = signal(SignalKind::interrupt()).map_err(AskDaemonError::io("install SIGINT"))?;

    let daemon = match super::bind(&socket).await? {
        Bound::Busy => {
            announce(BUSY_LINE)?;
            log_line(&format!(
                "ask daemon `{id}`: busy, another daemon serves {}",
                socket.display()
            ));
            return Ok(DaemonExit::Busy);
        }
        Bound::Serving(daemon) => daemon,
    };
    // #12655: one MCP set per daemon, started before `ready` so the cold
    // start is paid once and never by an ask; every engine shares it.
    let mcp = SharedMcp::default();
    let factory: EngineFactory = {
        let home = home.clone();
        let mcp = mcp.clone();
        Arc::new(move || {
            AskEngine::production(home.clone()).map(|e| e.with_shared_mcp(mcp.clone()))
        })
    };
    match factory() {
        Ok(engine) => engine.start_mcp().await,
        Err(e) => {
            tracing::warn!(error = %e, "ask daemon: no engine; MCP servers start with the first ask")
        }
    }
    // #12655: the live check reads t(ready) from the instance log.
    let ready_ms = epoch_ms();
    announce(READY_LINE)?;
    silence_stdout();
    let pid = std::process::id();
    log_line(&ready_log_line(&id, pid, ready_ms));
    log_line(&format!(
        "ask daemon `{id}`: serving {} as pid {pid}",
        socket.display()
    ));

    // #13766: in its own task, so a slow or absent search never holds the serve.
    let log = Arc::new(crate::runner::log::InstanceLog::stderr());
    at_start::spawn(vec![(home, log)]);

    let options = ServeOptions {
        health_socket,
        own_uid: trusty_common::uds::self_uid(),
        mcp,
        // #14805: the keeper's flows hold the idle exit.
        sign_in_flows: crate::aws_signin::flights::Flights::process(),
    };
    let shutdown = async move {
        tokio::select! {
            _ = term.recv() => {}
            _ = int.recv() => {}
        }
    };
    let summary = daemon
        .serve(options, factory, stdin_closed(), shutdown)
        .await;
    log_line(&format!(
        "ask daemon `{id}`: pid {pid} exited ({summary:?})"
    ));
    // #13116: only a signal (or a lost listener) is non-terminal.
    Ok(match summary.exit {
        ServeExit::Idle => DaemonExit::Idle,
        ServeExit::Shutdown => DaemonExit::Shutdown,
    })
}

/// Milliseconds since the Unix epoch; 0 on a clock before it.
fn epoch_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis())
}

/// The instance-log line stamped when the daemon printed `ready`.
///
/// Why: #12655 — the `ta ask` client reads the stdout `ready` line, so a live
/// check cannot see when it came; this separate stderr line carries the time
/// and leaves the stdout contract unchanged.
/// What: ``ask daemon `<id>`: ready at <epoch ms> ms, pid <pid>``. It holds
/// none of `: serving `, ` as pid `, `: pid ` or ` exited (`, the substrings
/// the launchers and `tests/ask_daemon.rs` parse.
/// Test: `tests::the_ready_log_line_carries_epoch_ms_and_pid`.
pub(super) fn ready_log_line(id: &str, pid: u32, ready_ms: u128) -> String {
    format!("ask daemon `{id}`: ready at {ready_ms} ms, pid {pid}")
}

/// Append one lifecycle line to stderr in a single write, so lines from
/// daemons sharing the instance log never interleave.
fn log_line(line: &str) {
    let _ = std::io::stderr().write_all(format!("{line}\n").as_bytes());
}

/// Print `line` on stdout for the spawner and flush it.
fn announce(line: &str) -> Result<(), AskDaemonError> {
    let mut out = std::io::stdout().lock();
    writeln!(out, "{line}")
        .and_then(|()| out.flush())
        .map_err(AskDaemonError::io("announce readiness"))
}

/// Point fd 1 at `/dev/null`.
///
/// Why: the spawner stops reading stdout after the readiness line; a later
/// stray `println!` would then fail on a closed pipe and panic.
fn silence_stdout() {
    match std::fs::OpenOptions::new().write(true).open("/dev/null") {
        Ok(null) => {
            // SAFETY: both descriptors are open for the duration of the call;
            // dup2 only replaces fd 1, which this process no longer reads.
            if unsafe { libc::dup2(null.as_raw_fd(), 1) } < 0 {
                tracing::warn!(error = %std::io::Error::last_os_error(), "stdout not redirected");
            }
        }
        Err(e) => tracing::warn!(error = %e, "stdout not redirected"),
    }
}

/// Resolve when stdin reaches EOF or fails: the spawner's release.
///
/// What: a plain thread does the blocking read, so the runtime's shutdown
/// never waits on it; the future wakes on the thread's message.
fn stdin_closed() -> impl std::future::Future<Output = ()> {
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
        let _ = tx.send(());
    });
    async move {
        let _ = rx.await;
    }
}

/// Log to stderr at `info`, or at `RUST_LOG`, without colour codes: stderr
/// is the instance log file when the daemon was spawned.
fn init_tracing() {
    let _ = tracing_subscriber::fmt()
        // #12654: AWS targets held at warn, see `log_filter`.
        .with_env_filter(log_filter(std::env::var("RUST_LOG").ok().as_deref()))
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .try_init();
}

/// Target prefix held at `warn` unless `RUST_LOG` names exactly it. A
/// directive target matches by string prefix, so `aws` covers `aws_config`,
/// `aws_credential_types`, `aws_sdk_*`, `aws_smithy_*` and `aws_sigv4`.
const AWS_LOG_GUARD: &str = "aws";

/// The ask daemon's log filter: `RUST_LOG` over `info`, AWS held at `warn`.
///
/// Why: #12654 — `aws_config::profile::credentials` logs the access key ID
/// at INFO when the Bedrock adapter builds its credential chain, and the
/// `info` default wrote it to the instance log. Same class as #8948.
/// What: `rust_log` when it parses, else `info`; then `aws=warn` unless a
/// static directive's target is exactly `aws`. The most specific target
/// wins, so an operator's `aws_config=info` opens only that target.
/// Test: `aws_credential_info_stays_out_of_the_ask_daemon_log`,
/// `an_explicit_aws_directive_is_honoured_and_a_bad_rust_log_keeps_the_guard`.
pub(crate) fn log_filter(rust_log: Option<&str>) -> tracing_subscriber::EnvFilter {
    use tracing_subscriber::EnvFilter;
    let base = rust_log
        .filter(|s| EnvFilter::try_new(s).is_ok())
        .unwrap_or("info");
    // #12654: a span-scoped `aws[..]` directive does not replace the guard.
    let named = base
        .split(',')
        .filter(|d| !d.contains('['))
        .filter_map(|d| d.split('=').next())
        .any(|target| target == AWS_LOG_GUARD);
    if named {
        return EnvFilter::new(base);
    }
    // `base` was validated above and the guard is a literal, so
    // `EnvFilter::new` drops no directive.
    EnvFilter::new(format!("{base},{AWS_LOG_GUARD}=warn"))
}
