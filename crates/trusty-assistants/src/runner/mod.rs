//! The Assistant Runner: one OS process serving every assistant instance
//! (#12951, epic #13150 phase P3).
//!
//! Why: one host service runs all instances' work, in place of one ask
//! daemon per instance (owner ruling Dq0). Assistants stay resident: the
//! Runner holds each instance's lease for ever, so no instance exits idle.
//! The Runner has no scheduler; trusty-events delivers due work (P4).
//! What: [`host`] runs one supervisor task per [`Instance`]. A supervisor
//! binds the instance's existing socket ([`crate::ask::daemon::bind`]),
//! starts its MCP set once, then serves it with
//! [`crate::ask::daemon::BoundDaemon::serve`] and a never-resolving lease.
//! A bind failure, a busy socket, a lost listener or a panic is retried
//! after a capped [`Backoff`]; the other instances keep serving. Socket
//! paths, the wire protocol and the per-instance ask lock are unchanged, so
//! `ta ask`, the console and ta-chat change nothing. [`run`] is the
//! `ta runner` CLI; [`log`] routes each instance's lines to its own log.
//! Test: `tests` (in process) and `tests/runner.rs` (the built binary).

pub mod log;
mod run;

// #12951: `pub(crate)` so the gate tests can run on the Runner path (AC4).
#[cfg(test)]
pub(crate) mod tests;

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, oneshot, watch};

use crate::ask::SharedMcp;
use crate::ask::daemon::{Bound, EngineFactory, ServeExit, ServeOptions, bind};
use log::InstanceLog;

pub use run::{RunnerError, cli, run_runner};

/// Retry delays after an instance fails: doubling from `first`, capped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Backoff {
    pub first: Duration,
    pub cap: Duration,
}

impl Backoff {
    /// Production delays: 1 s doubling to 60 s.
    pub const DEFAULT: Self = Self {
        first: Duration::from_secs(1),
        cap: Duration::from_secs(60),
    };

    /// The wait before retry number `failures` (1-based); never above `cap`.
    /// Test: `tests::backoff_doubles_and_stays_under_the_cap`.
    pub fn delay(&self, failures: u32) -> Duration {
        let factor = 1u32
            .checked_shl(failures.saturating_sub(1))
            .unwrap_or(u32::MAX);
        self.first.saturating_mul(factor).min(self.cap)
    }
}

/// One instance the Runner hosts.
#[derive(Clone)]
pub struct Instance {
    /// The instance id, for log lines.
    pub id: String,
    /// The instance's existing ask socket.
    pub socket: PathBuf,
    /// Builds the instance's engine from its own home and config.
    pub factory: EngineFactory,
    /// The MCP set every ask of this instance shares.
    pub mcp: SharedMcp,
    /// Where this instance's lines go.
    pub log: Arc<InstanceLog>,
}

/// What [`host`] needs besides the instances.
#[derive(Debug, Clone, Copy)]
pub struct HostOptions {
    /// The uid a client must have; production passes this process's uid.
    pub own_uid: u32,
    pub backoff: Backoff,
}

/// One instance's record after [`host`] returns.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InstanceSummary {
    pub id: String,
    /// Serves started (a bind that succeeded).
    pub serves: usize,
    /// Failed attempts: bind errors, busy sockets, lost listeners, panics.
    pub failures: usize,
    /// Asks answered across every serve.
    pub answered: usize,
}

/// Serve every instance until `shutdown` resolves.
///
/// Why: AC1 of #12951 — the one host service answers each instance's asks.
/// What: one supervised task per instance (see the module doc). `ready` is
/// sent once every instance has made its first attempt, served or failed.
/// On `shutdown` every serve stops (in-flight asks are cancelled, sockets
/// removed) and each instance's summary is returned in input order.
/// Test: `tests::two_instances_answer_through_one_process`,
/// `tests::runner_instance_never_exits_idle`,
/// `tests::one_instance_failing_leaves_the_others_serving`,
/// `tests::asks_to_two_instances_overlap`.
pub async fn host(
    instances: Vec<Instance>,
    options: HostOptions,
    ready: oneshot::Sender<()>,
    shutdown: impl Future<Output = ()>,
) -> Vec<InstanceSummary> {
    let (stop_tx, stop_rx) = watch::channel(false);
    let (first_tx, mut first_rx) = mpsc::channel::<()>(instances.len().max(1));
    let count = instances.len();
    let tasks: Vec<_> = instances
        .into_iter()
        .map(|instance| {
            let log = Arc::clone(&instance.log);
            let work = guard(instance, options, stop_rx.clone(), first_tx.clone());
            tokio::spawn(log::scope(log, work))
        })
        .collect();
    drop(first_tx);
    tokio::spawn(async move {
        for _ in 0..count {
            if first_rx.recv().await.is_none() {
                break;
            }
        }
        let _ = ready.send(());
    });
    shutdown.await;
    let _ = stop_tx.send(true);
    let mut summaries = Vec::with_capacity(tasks.len());
    for task in tasks {
        match task.await {
            Ok(summary) => summaries.push(summary),
            Err(e) => tracing::error!(error = %e, "runner: an instance guard ended abnormally"),
        }
    }
    summaries
}

/// Re-run [`supervise`] after a panic, with backoff, until the stop.
///
/// Why: Dq0 accepts that a fault may take every assistant down, but a panic
/// caught by the runtime need not; the instance restarts alone.
async fn guard(
    instance: Instance,
    options: HostOptions,
    stop: watch::Receiver<bool>,
    first: mpsc::Sender<()>,
) -> InstanceSummary {
    let mut total = InstanceSummary {
        id: instance.id.clone(),
        ..InstanceSummary::default()
    };
    let mut first = Some(first);
    loop {
        let work = supervise(instance.clone(), options, stop.clone(), first.take());
        let run = tokio::spawn(log::scope(Arc::clone(&instance.log), work));
        match run.await {
            Ok(summary) => {
                total.serves += summary.serves;
                total.failures += summary.failures;
                total.answered += summary.answered;
                return total;
            }
            Err(e) => {
                // #12951: a panicked serve left its socket file; the next bind
                // takes it over (nobody serves it).
                total.failures += 1;
                let delay = options.backoff.delay(saturating_u32(total.failures));
                instance.log.line(&format!(
                    "runner `{}`: instance task failed ({e}); restarting in {}s",
                    instance.id,
                    delay.as_secs_f32()
                ));
                if wait_or_stop(delay, stop.clone()).await {
                    return total;
                }
            }
        }
    }
}

/// Bind, warm and serve one instance; retry with backoff until the stop.
async fn supervise(
    instance: Instance,
    options: HostOptions,
    stop: watch::Receiver<bool>,
    mut first: Option<mpsc::Sender<()>>,
) -> InstanceSummary {
    let Instance {
        id,
        socket,
        factory,
        mcp,
        log,
    } = instance;
    let mut summary = InstanceSummary {
        id: id.clone(),
        ..InstanceSummary::default()
    };
    let mut failures: u32 = 0;
    let pid = std::process::id();
    loop {
        if *stop.borrow() {
            return summary;
        }
        let failed = match bind(&socket).await {
            Ok(Bound::Serving(daemon)) => {
                failures = 0;
                summary.serves += 1;
                // #12951: one MCP set per instance, started before it serves;
                // a restart starts a fresh one.
                mcp.reset();
                match factory() {
                    Ok(engine) => engine.start_mcp().await,
                    Err(e) => {
                        tracing::warn!(error = %e, "runner: no engine; MCP starts with the first ask")
                    }
                }
                announce(&mut first);
                log.line(&format!(
                    "runner `{id}`: serving {} as pid {pid}",
                    socket.display()
                ));
                let serve_options = ServeOptions {
                    // #12951: the Runner serves `agents.health` once, not per instance.
                    health_socket: None,
                    own_uid: options.own_uid,
                    mcp: mcp.clone(),
                };
                let ended = stopped(stop.clone());
                // #12951: the lease never resolves, so the instance never exits idle.
                let served = daemon
                    .serve(
                        serve_options,
                        Arc::clone(&factory),
                        std::future::pending(),
                        ended,
                    )
                    .await;
                summary.answered += served.answered;
                log.line(&format!("runner `{id}`: pid {pid} exited ({served:?})"));
                if *stop.borrow() {
                    return summary;
                }
                // Only a lost listener ends a serve without the stop.
                debug_assert_eq!(served.exit, ServeExit::Shutdown);
                "the listener failed".to_string()
            }
            Ok(Bound::Busy) => format!("busy, another process serves {}", socket.display()),
            Err(e) => e.to_string(),
        };
        announce(&mut first);
        failures = failures.saturating_add(1);
        summary.failures += 1;
        let delay = options.backoff.delay(failures);
        log.line(&format!(
            "runner `{id}`: not serving ({failed}); retry {failures} in {}s",
            delay.as_secs_f32()
        ));
        if wait_or_stop(delay, stop.clone()).await {
            return summary;
        }
    }
}

/// Report this instance's first attempt to [`host`]'s readiness count.
fn announce(first: &mut Option<mpsc::Sender<()>>) {
    if let Some(tx) = first.take() {
        let _ = tx.try_send(());
    }
}

/// Wait `delay`; `true` when the stop came first.
async fn wait_or_stop(delay: Duration, mut stop: watch::Receiver<bool>) -> bool {
    let stopped = tokio::select! {
        () = tokio::time::sleep(delay) => None,
        _ = stop.wait_for(|s| *s) => Some(true),
    };
    stopped.unwrap_or_else(|| *stop.borrow())
}

/// Resolve once the Runner is stopping.
async fn stopped(mut stop: watch::Receiver<bool>) {
    let _ = stop.wait_for(|s| *s).await;
}

fn saturating_u32(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}
