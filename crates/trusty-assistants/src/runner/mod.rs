//! One local control socket for assistant work. Committed jobs are dispatched
//! to the same instance worker used by standalone TA so both entry points share
//! the writer lock, credential scope and cancellation path during migration.
mod dispatch;
mod ledger;
mod wire;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::{Context, Result, anyhow};
use tokio::net::UnixListener;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::watch;
use tokio::task::JoinSet;

use self::ledger::{Job, Ledger, Work};
use crate::ask::daemon::{self, AskReply, OwnedSocketPath, ReplyErrorKind, ReplyOutcome};

struct Shared {
    ledger: Mutex<Ledger>,
    changed: watch::Sender<u64>,
    dir: PathBuf,
}

impl Shared {
    fn ledger(&self) -> Result<MutexGuard<'_, Ledger>> {
        self.ledger
            .lock()
            .map_err(|_| anyhow!("runner ledger lock poisoned"))
    }

    fn notify(&self) {
        self.changed
            .send_modify(|generation| *generation = generation.wrapping_add(1));
    }
}

fn failure(protocol: u32, message: impl ToString) -> AskReply {
    AskReply {
        protocol,
        daemon_pid: std::process::id(),
        outcome: ReplyOutcome::Error {
            kind: ReplyErrorKind::Ask,
            message: message.to_string(),
        },
    }
}

fn protocol(job: &Job) -> u32 {
    match &job.work {
        Work::Ask(request) => request.protocol,
        Work::Handoff { .. } => daemon::PROTOCOL_VERSION,
    }
}

/// Serve one host until SIGINT or SIGTERM. Bind before recovering claimed jobs:
/// a second service must never mark work in the live owner as interrupted.
pub async fn run() -> Result<()> {
    let dir = daemon::data_dir()?;
    let socket = trusty_common::assistant_runner::configured_socket(&dir)?
        .unwrap_or_else(|| dir.join("runner.sock"));
    let mut term = signal(SignalKind::terminate())?;
    let mut int = signal(SignalKind::interrupt())?;
    let listener = trusty_common::uds::bind_singleton_hardened(&socket).await?;
    let owned = OwnedSocketPath::capture(&socket)?;
    let state = Arc::new(Shared {
        ledger: Mutex::new(Ledger::open(&dir)?),
        changed: watch::channel(0).0,
        dir,
    });
    let schedule = crate::runner_cli::schedule(socket.clone());
    tokio::pin!(schedule);
    let mut scheduler_exit = None;
    let result = serve(listener, state, async {
        tokio::select! {
            _ = term.recv() => (),
            _ = int.recv() => (),
            result = &mut schedule => scheduler_exit = Some(result),
        }
    })
    .await;
    owned.remove();
    result?;
    if let Some(exit) = scheduler_exit {
        exit.context("runner scheduler failed")?;
        anyhow::bail!("runner scheduler unexpectedly stopped");
    }
    Ok(())
}

/// One concurrent turn per instance (the existing single-writer boundary).
/// Leave a slot for interactive traffic even when scheduled jobs fill the pool.
const MAX_WORKERS: usize = 16;
const MAX_CLIENTS: usize = 256;

async fn serve(
    listener: UnixListener,
    state: Arc<Shared>,
    shutdown: impl Future<Output = ()>,
) -> Result<()> {
    let mut jobs = JoinSet::new();
    let mut clients = JoinSet::new();
    let mut active = HashSet::new();
    let mut changed = state.changed.subscribe();
    let mut warm = dispatch::WarmWorkers::default();
    tokio::pin!(shutdown);
    loop {
        let pending = state.ledger()?.pending_heads()?;
        for job in pending {
            let background = matches!(&job.work, Work::Handoff { .. })
                || matches!(&job.work, Work::Ask(ask) if ask.origin == Some(crate::ask::AskOrigin::Plan));
            if active.len() >= MAX_WORKERS - usize::from(background)
                || !active.insert(job.assistant.clone())
            {
                continue;
            }
            let state = Arc::clone(&state);
            let mut lease = warm.take(&job.assistant);
            jobs.spawn(async move {
                let assistant = job.assistant.clone();
                let result = dispatch::run(&state, job, &mut lease).await;
                (assistant, result, lease)
            });
        }
        let expiry = warm.next_expiry();
        tokio::select! {
            _ = &mut shutdown => break,
            _ = changed.changed() => {},
            _ = async { if let Some(t) = expiry { tokio::time::sleep_until(t).await } else { std::future::pending().await } } => warm.expire(),
            Some(done) = jobs.join_next() => {
                let (assistant, result, lease) = done.context("assistant dispatch task stopped")?;
                active.remove(&assistant);
                result?;
                warm.put(assistant, lease);
            }
            Some(_) = clients.join_next() => {},
            accepted = listener.accept(), if clients.len() < MAX_CLIENTS => {
                let (stream, _) = accepted?;
                if trusty_common::uds::ensure_peer_is_self(&stream).is_ok() {
                    let state = Arc::clone(&state);
                    clients.spawn(async move {
                        if let Err(e) = wire::serve(stream, &state).await {
                            tracing::debug!(error=%e, "runner client ended");
                        }
                    });
                }
            }
        }
    }
    // Dropping an upstream socket cancels its worker's ask. Workers started by
    // us exit when their stdin lease is released. Never terminate legacy workers.
    jobs.shutdown().await;
    clients.shutdown().await;
    drop(warm);
    Ok(())
}
