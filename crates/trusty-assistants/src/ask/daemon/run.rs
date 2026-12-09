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
    AskDaemonError, BUSY_LINE, Bound, EngineFactory, READY_LINE, ServeOptions, data_dir,
    instance_socket_in, resolve_home,
};
use crate::ask::{AskEngine, SharedMcp};

// #12655: MCP startup runs before `ready`, so it must fit the client's wait.
const _: () =
    assert!(trusty_code::mcp::spawn::HANDSHAKE_TIMEOUT.as_secs() < super::START_BUDGET.as_secs());

/// Run the ask daemon for `raw_id` until it is idle or signalled.
///
/// Why: the process the `ta ask` client starts on demand.
/// What, in order: refuse an unknown instance, then a stopped one (#12453:
/// an error before the bind, so the exit is non-zero and the reason is on
/// stderr, the instance log when spawned); install SIGTERM/SIGINT
/// handlers; bind the instance socket ([`super::bind`]). `busy` on stdout
/// means another daemon serves it, and this one exits 0. Otherwise start the
/// MCP servers every ask shares (#12655; each is bounded by the 10 s
/// handshake, inside the client's 15 s start budget), print `ready`, point
/// stdout at `/dev/null`, and serve. The spawner holds the
/// daemon's stdin; its EOF is the release the idle exit waits for, so a
/// daemon run by hand from a terminal stays until that terminal closes stdin
/// or sends a signal. Lifecycle lines go to stderr, the instance log when
/// spawned. A bind failure is an error before `ready`, which the client
/// reports with the log path.
/// Test: `ask_starts_the_daemon_on_demand_and_it_exits_idle`,
/// `a_second_ask_reuses_the_running_daemon`, `stopped_stays_stopped` (`tests/ask_daemon.rs`);
/// the shared MCP set is `engines_sharing_the_set_spawn_each_server_once`.
pub async fn run_daemon(raw_id: &str) -> Result<(), AskDaemonError> {
    init_tracing();
    let home = resolve_home(None, raw_id)?;
    if let Some(reason) = crate::lifecycle::refusal(&home) {
        return Err(AskDaemonError::Stopped(reason));
    }
    let id = home.id().to_string();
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
            return Ok(());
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

    let options = ServeOptions {
        health_socket,
        own_uid: trusty_common::uds::self_uid(),
        mcp,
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
    Ok(())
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
pub(super) fn log_filter(rust_log: Option<&str>) -> tracing_subscriber::EnvFilter {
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
