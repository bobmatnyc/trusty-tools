use std::collections::HashMap;
use std::time::Duration;

use super::ledger::{Job, JobState, Work};
use super::{Shared, failure, protocol};
use crate::ask::daemon::{
    self, AskReply, AskRequest, DaemonLauncher, MAX_LINE_BYTES, ReplyOutcome,
};
use anyhow::{Result, bail, ensure};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::process::ChildStdin;
use tokio::time::Instant;

const WARM_IDLE: Duration = Duration::from_secs(60);

#[derive(Default)]
pub(super) struct WarmWorkers(HashMap<String, (Instant, ChildStdin)>);

impl WarmWorkers {
    pub fn take(&mut self, assistant: &str) -> Option<ChildStdin> {
        self.0.remove(assistant).map(|(_, lease)| lease)
    }
    pub fn put(&mut self, assistant: String, lease: Option<ChildStdin>) {
        if let Some(lease) = lease {
            self.0
                .insert(assistant, (Instant::now() + WARM_IDLE, lease));
        }
    }
    pub fn next_expiry(&self) -> Option<Instant> {
        self.0.values().map(|(expiry, _)| *expiry).min()
    }
    pub fn expire(&mut self) {
        self.0.retain(|_, (expiry, _)| *expiry > Instant::now());
    }
}

async fn exchange(mut worker: UnixStream, ask: &AskRequest) -> Result<AskReply> {
    let mut bytes = serde_json::to_vec(ask)?;
    bytes.push(b'\n');
    worker.write_all(&bytes).await?;
    let mut line = Vec::new();
    BufReader::new(&mut worker)
        .take(MAX_LINE_BYTES)
        .read_until(b'\n', &mut line)
        .await?;
    ensure!(
        line.last() == Some(&b'\n'),
        "worker disconnected before a complete reply"
    );
    let reply: AskReply = serde_json::from_slice(&line)?;
    ensure!(reply.protocol == ask.protocol, "worker protocol mismatch");
    Ok(reply)
}

pub(super) async fn run(shared: &Shared, job: Job, lease: &mut Option<ChildStdin>) -> Result<()> {
    let mut changed = shared.changed.subscribe();
    // Worker discovery or startup cannot execute the job: claim only once
    // the worker is ready. A crash while warming leaves the job pending.
    let socket = match &job.work {
        Work::Ask(_) => {
            let opened = async {
                let home = daemon::resolve_home(None, &job.assistant)?;
                daemon::connect_worker(&home, &shared.dir, &DaemonLauncher::current_exe()?).await
            }
            .await;
            match opened {
                Ok((socket, new)) => {
                    if new.is_some() {
                        *lease = new;
                    }
                    Some(socket)
                }
                Err(error) => {
                    let mut ledger = shared.ledger()?;
                    if ledger.claim(&job.id)? {
                        ledger.finish(&job.id, &failure(protocol(&job), error))?;
                    }
                    shared.notify();
                    return Ok(());
                }
            }
        }
        Work::Handoff { .. } => None,
    };
    if !shared.ledger()?.claim(&job.id)? {
        return Ok(());
    }
    shared.notify();
    let execute = async {
        match (&job.work, socket) {
            (Work::Ask(ask), Some(socket)) => {
                let mut request = ask.clone();
                request.runner_job_id = Some(job.id.clone());
                exchange(socket, &request).await
            }
            (Work::Handoff { key }, _) => {
                let answer = crate::runner_cli::approve_handoff(&job.assistant, key).await?;
                Ok(AskReply {
                    protocol: protocol(&job),
                    daemon_pid: std::process::id(),
                    outcome: ReplyOutcome::Answer { answer },
                })
            }
            _ => bail!("ask has no worker"),
        }
    };
    tokio::pin!(execute);
    loop {
        tokio::select! {
            reply = &mut execute => {
                let mut ledger = shared.ledger()?;
                if ledger.get(&job.id)?.is_some_and(|job| job.state == JobState::Running) {
                    match reply {
                        Ok(reply) => ledger.finish(&job.id, &reply)?,
                        Err(e) => {
                            tracing::warn!(job_id=%job.id, error=%e, "runner dispatch needs reconciliation");
                            ledger.interrupt(&job.id)?;
                        }
                    }
                }
                break;
            }
            _ = changed.changed() => {
                if !shared.ledger()?.get(&job.id)?.is_some_and(|job| job.state == JobState::Running) {
                    break;
                }
            }
        }
    }
    shared.notify();
    Ok(())
}
