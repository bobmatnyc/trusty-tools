//! `ta runner run|install-agent`: the Runner process and its LaunchAgent
//! (#12951).
//!
//! Why/What: see the parent module. This file is the process glue — the
//! instance list, signals, the `agents.health` socket, readiness and
//! logging — around [`super::host`].
//! Test: `tests/runner.rs` drives it as a real process.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use thiserror::Error;
use tokio::signal::unix::{SignalKind, signal};

use super::log::{InstanceLog, RoutedWriter};
use super::{Backoff, HostOptions, Instance, host};
use crate::ask::daemon::{
    AskDaemonError, DaemonExitCode, EXIT_SIGNALLED, EngineFactory, READY_LINE, data_dir,
    instance_log_in, instance_socket_in,
};
use crate::ask::{AskEngine, SharedMcp};
use crate::assistants::{AssistantHome, AssistantInstanceId};
use crate::plan::agent::Unit;

/// `ta runner`'s usage text.
pub const RUNNER_USAGE: &str = "usage: ta runner run | install-agent [--dry-run] [--data-dir <dir>]\n\n\
  run            Serve every configured, non-stopped assistant instance in this one process\n\
  install-agent  Write the LaunchAgent plist (loads nothing)\n";

/// Why the Runner could not start.
#[derive(Debug, Error)]
pub enum RunnerError {
    /// The assistants root could not be resolved or read.
    #[error("assistant homes: {0}")]
    Homes(String),
    /// The trusty-agents data directory could not be resolved.
    #[error(transparent)]
    Data(#[from] AskDaemonError),
    /// No instance may be hosted: none exists, or every one is stopped.
    #[error("no assistant instance to host under {}", .0.display())]
    NoInstances(PathBuf),
    /// A signal handler could not be installed.
    #[error("install {what}: {source}")]
    Signal {
        what: &'static str,
        #[source]
        source: std::io::Error,
    },
}

/// `ta runner <verb>`.
/// Test: `runner_help_and_unknown_verbs` (`tests/runner.rs`).
pub async fn cli(args: &[String]) -> anyhow::Result<()> {
    match args.first().map(String::as_str) {
        None | Some("--help" | "-h" | "help") => {
            print!("{RUNNER_USAGE}");
            Ok(())
        }
        Some("run") if args.len() == 1 => match run_runner().await? {
            0 => Ok(()),
            code => Err(DaemonExitCode(code).into()),
        },
        Some("install-agent") => {
            let flags = crate::plan::cli::scan(&args[1..])?;
            crate::plan::cli_run::install_agent_unit(&flags, Unit::Runner)
        }
        Some(other) => {
            eprint!("{RUNNER_USAGE}");
            anyhow::bail!("unknown runner argument `{other}`")
        }
    }
}

/// Run the Runner until SIGTERM or SIGINT; the exit status is then
/// [`EXIT_SIGNALLED`].
///
/// Why: the one process the LaunchAgent `com.trusty.assistants.runner`
/// keeps alive (`KeepAlive {SuccessfulExit=false}`): 143 brings it back.
/// What, in order: list the instances under the assistants root; skip a
/// stopped one (its refusal goes to its log); refuse when none is left;
/// install the signal handlers; serve `agents.health` once; [`host`] every
/// instance with its own home, config, MCP set and log; print `ready` on
/// stdout once each instance made its first attempt. Per-instance settings
/// come from the instance's home, never from this process's environment.
/// Test: `two_instances_answer_through_one_runner_process`,
/// `a_signalled_runner_exits_143`, `a_stopped_instance_is_not_hosted`
/// (`tests/runner.rs`).
pub async fn run_runner() -> Result<i32, RunnerError> {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(crate::ask::daemon::log_filter(
            std::env::var("RUST_LOG").ok().as_deref(),
        ))
        .with_writer(RoutedWriter)
        .with_ansi(false)
        .try_init();
    let root =
        crate::assistants::assistants_root().map_err(|e| RunnerError::Homes(e.to_string()))?;
    let data = data_dir()?;
    let instances = instances_under(&root, &data)?;
    if instances.is_empty() {
        return Err(RunnerError::NoInstances(root));
    }
    let signal_error = |what| move |source| RunnerError::Signal { what, source };
    let mut term = signal(SignalKind::terminate()).map_err(signal_error("SIGTERM"))?;
    let mut int = signal(SignalKind::interrupt()).map_err(signal_error("SIGINT"))?;
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let health = spawn_health(stop_rx);

    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        if ready_rx.await.is_ok() {
            let mut out = std::io::stdout().lock();
            let _ = writeln!(out, "{READY_LINE}").and_then(|()| out.flush());
        }
    });
    let pid = std::process::id();
    let ids: Vec<String> = instances.iter().map(|i| i.id.clone()).collect();
    let logs: Vec<Arc<InstanceLog>> = instances.iter().map(|i| Arc::clone(&i.log)).collect();
    process_line(
        &logs,
        &format!("runner: pid {pid} hosting {}", ids.join(", ")),
    );
    let shutdown = async move {
        tokio::select! {
            _ = term.recv() => {}
            _ = int.recv() => {}
        }
    };
    let options = HostOptions {
        own_uid: trusty_common::uds::self_uid(),
        backoff: Backoff::DEFAULT,
    };
    let summaries = host(instances, options, ready_tx, shutdown).await;
    let _ = stop_tx.send(true);
    if let Some(health) = health {
        let _ = health.await;
    }
    process_line(&logs, &format!("runner: pid {pid} stopped ({summaries:?})"));
    Ok(EXIT_SIGNALLED)
}

/// A process-wide line: on stderr and in every hosted instance's log, since
/// launchd discards the Runner's stderr (#12951: no new log file).
fn process_line(logs: &[Arc<InstanceLog>], line: &str) {
    let _ = std::io::stderr().write_all(format!("{line}\n").as_bytes());
    for log in logs {
        log.line(line);
    }
}

/// Every hostable instance under `root`, sorted by id.
///
/// What: a stopped instance (a recorded stop or an unreadable marker) is
/// skipped and its refusal appended to its own log; it needs a Runner
/// restart after a resume, as adding an instance does.
/// Test: `a_stopped_instance_is_not_hosted` (`tests/runner.rs`).
fn instances_under(root: &Path, data: &Path) -> Result<Vec<Instance>, RunnerError> {
    let ids = crate::assistants::list_instances(root)
        .map_err(|e| RunnerError::Homes(format!("read {}: {e}", root.display())))?;
    let mut hosted = Vec::new();
    for id in ids {
        let log = Arc::new(InstanceLog::at(instance_log_in(data, &id)));
        let home = AssistantHome::under(root, id.clone());
        if let Some(reason) = crate::lifecycle::refusal(&home) {
            log.line(&format!("runner `{id}`: not hosted ({reason})"));
            continue;
        }
        hosted.push(instance(home, &id, data, log));
    }
    Ok(hosted)
}

/// The [`Instance`] for `home`: its socket, its own engine and MCP set.
fn instance(
    home: AssistantHome,
    id: &AssistantInstanceId,
    data: &Path,
    log: Arc<InstanceLog>,
) -> Instance {
    let mcp = SharedMcp::default();
    let factory: EngineFactory = {
        let mcp = mcp.clone();
        Arc::new(move || {
            AskEngine::production(home.clone()).map(|e| e.with_shared_mcp(mcp.clone()))
        })
    };
    Instance {
        id: id.to_string(),
        socket: instance_socket_in(data, id),
        factory,
        mcp,
        log,
    }
}

/// Serve the #11550 `agents.health` socket once for the whole process.
fn spawn_health(
    mut stop: tokio::sync::watch::Receiver<bool>,
) -> Option<tokio::task::JoinHandle<()>> {
    let path = match trusty_agents_common::health::agents_socket() {
        Ok(path) => path,
        Err(e) => {
            tracing::warn!(error = %e, "agents.health socket unresolved; not served");
            return None;
        }
    };
    Some(tokio::spawn(async move {
        let shutdown = async move {
            let _ = stop.wait_for(|s| *s).await;
        };
        if let Err(e) = crate::operations::health_socket::serve_at(&path, shutdown).await {
            tracing::warn!(socket = %path.display(), error = %e, "agents.health not served");
        }
    }))
}
