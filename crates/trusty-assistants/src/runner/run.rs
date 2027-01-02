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
use super::{Backoff, HostOptions, Instance, MIN_STABLE, host};
use crate::ask::daemon::{
    AskDaemonError, DaemonExitCode, EXIT_SIGNALLED, EngineFactory, READY_LINE, data_dir,
    instance_log_in, instance_socket_in,
};
use crate::ask::{AskEngine, SharedMcp};
use crate::assistants::{AssistantHome, AssistantInstanceId};
use crate::operations::knowledge_pipeline::indexing::at_start;
use crate::plan::agent::Unit;

/// `ta runner`'s usage text.
// #13141: install-agent shares `ta plan install-agent`'s flags, `--load` too.
pub const RUNNER_USAGE: &str = "usage: ta runner run | install-agent [--dry-run] [--data-dir <dir>] [--load [--restart]]\n\n\
  run            Serve every configured, non-stopped assistant instance in this one process\n\
  install-agent  Write the LaunchAgent plist; --load also loads it into launchd\n";

/// Why the Runner could not start.
#[derive(Debug, Error)]
pub enum RunnerError {
    /// The assistants root could not be resolved or read.
    #[error("assistant homes: {0}")]
    Homes(String),
    /// The trusty-agents data directory could not be resolved.
    #[error(transparent)]
    Data(#[from] AskDaemonError),
    /// No instance may be hosted: none exists, or every one was skipped.
    // #14745: a skip is a stop or an engine that cannot start; say both.
    #[error(
        "no assistant instance to host under {}: none exists, or every one is \
         stopped or has an engine that cannot start (each skipped instance's log says why)",
        .0.display()
    )]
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
/// #12951 fix round: a startup error and a panic are also recorded in the
/// existing instance logs ([`record_in_instance_logs`]), since launchd
/// discards stderr; a repeated record is written once.
/// Test: `two_instances_answer_through_one_runner_process`,
/// `a_signalled_runner_exits_143`, `a_stopped_instance_is_not_hosted`,
/// `a_startup_error_is_recorded_once_in_the_instance_logs` (`tests/runner.rs`).
pub async fn run_runner() -> Result<i32, RunnerError> {
    install_panic_record();
    let result = run_hosted().await;
    if let Err(e) = &result {
        // #12951 fix round: no pid, so a KeepAlive restart repeats the line exactly.
        record_in_instance_logs(&format!("runner: not started ({e})"));
    }
    result
}

/// [`run_runner`] without the failure record.
async fn run_hosted() -> Result<i32, RunnerError> {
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
    // #13766: in its own task beside the serves; one instance's index at a time.
    let homes: Vec<(AssistantHome, Arc<InstanceLog>)> = instances
        .iter()
        .filter_map(|i| Some((AssistantInstanceId::new(&i.id).ok()?, Arc::clone(&i.log))))
        .map(|(id, log)| (AssistantHome::under(&root, id), log))
        .collect();
    // File store: a scan at start, then every interval, beside the serves.
    let _scans = crate::filestore::periodic::spawn(homes.clone(), crate::filestore::SCAN_INTERVAL);
    at_start::spawn(homes);
    let shutdown = async move {
        tokio::select! {
            _ = term.recv() => {}
            _ = int.recv() => {}
        }
    };
    let options = HostOptions {
        own_uid: trusty_common::uds::self_uid(),
        backoff: Backoff::DEFAULT,
        min_stable: MIN_STABLE,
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

/// Append `line` once to every existing `trusty-agents-<id>.log` in the
/// data directory, and write it to stderr.
///
/// Why: #12951 fix round — launchd discards the Runner's stderr, and the
/// plan adds no log file, so a startup failure or a panic is recorded in the
/// instance logs that already exist. A data directory that cannot be
/// resolved leaves stderr only.
/// What: [`InstanceLog::line_once`], so a KeepAlive restart loop adds no
/// line while the failure is unchanged. No file is created.
/// Test: `a_startup_error_is_recorded_once_in_the_instance_logs` (`tests/runner.rs`).
pub(super) fn record_in_instance_logs(line: &str) {
    let _ = std::io::stderr().write_all(format!("{line}\n").as_bytes());
    let Ok(data) = data_dir() else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(&data) else {
        return;
    };
    let mut logs: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("trusty-agents-") && n.ends_with(".log"))
        })
        .collect();
    logs.sort();
    for path in logs {
        let _ = InstanceLog::at(path).line_once(line);
    }
}

/// Chain a panic hook that records the panic in the instance logs.
fn install_panic_record() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        record_in_instance_logs(&format!(
            "runner: pid {} panicked: {info}",
            std::process::id()
        ));
        previous(info);
    }));
}

/// Every hostable instance under `root`, sorted by id.
///
/// What: a stopped instance (a recorded stop or an unreadable marker), or
/// one whose engine cannot be built (#14745: an undefined declared AWS
/// profile), is skipped and its reason appended to its own log, once per
/// state change (#12951 fix round: a restart loop adds nothing); it needs a
/// Runner restart after a resume or a fix, as adding an instance does.
/// Test: `a_stopped_instance_is_not_hosted`,
/// `an_instance_with_an_undefined_profile_is_not_hosted` (`tests/runner.rs`).
fn instances_under(root: &Path, data: &Path) -> Result<Vec<Instance>, RunnerError> {
    let ids = crate::assistants::list_instances(root)
        .map_err(|e| RunnerError::Homes(format!("read {}: {e}", root.display())))?;
    let mut hosted = Vec::new();
    for id in ids {
        let log = Arc::new(InstanceLog::at(instance_log_in(data, &id)));
        let home = AssistantHome::under(root, id.clone());
        if let Some(reason) = crate::lifecycle::refusal(&home) {
            // #12951 fix round: once per state change, not per KeepAlive restart.
            let _ = log.line_once(&format!("runner `{id}`: not hosted ({reason})"));
            continue;
        }
        // #14745: an engine that cannot be built (an undefined declared AWS
        // profile) is not hosted; every other instance still is.
        if let Err(e) = crate::ask::declared_aws::check_at_start(&home) {
            let _ = log.line_once(&format!("runner `{id}`: not hosted ({e})"));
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
