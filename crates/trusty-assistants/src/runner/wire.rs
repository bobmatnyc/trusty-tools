//! The owner-only local API. A durable keyed submission can reconnect after a
//! timeout and retrieve the original outcome; a short-lived unkeyed ask keeps
//! the prior cancel-on-disconnect contract.
use std::time::Duration;

use anyhow::{Result, anyhow, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixStream, unix::OwnedReadHalf};
use trusty_common::assistant_runner::JobRequest;

use super::ledger::{Job, JobState};
use super::{Shared, failure, protocol};
use crate::ask::daemon::{self, AskRequest, MAX_LINE_BYTES, ReplyOutcome};

const MAX_ENVELOPE: u64 = MAX_LINE_BYTES + 4096;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Command {
    Status {
        job_id: String,
    },
    List,
    Cancel {
        job_id: String,
    },
    Reconcile {
        job_id: String,
        outcome: String,
    },
    ApproveHandoff {
        assistant: String,
        key: String,
        job_id: String,
        parent_job_id: Option<String>,
    },
}

fn status(job: &Job) -> Value {
    json!({
        "job_id": job.id,
        "assistant": job.assistant,
        "parent_job_id": job.parent_job_id,
        "state": job.state,
        "outcome": job.reply.as_ref().map(|r| match &r.outcome {
            ReplyOutcome::Answer { .. } => "answer",
            ReplyOutcome::Error { .. } => "error",
        }),
    })
}

fn cancel(shared: &Shared, id: &str) -> Result<()> {
    let mut ledger = shared.ledger()?;
    if !ledger.cancel_pending(id)? {
        ledger.interrupt(id)?;
    }
    shared.notify();
    Ok(())
}

async fn await_reply(
    job: Job,
    durable: bool,
    read: &mut BufReader<OwnedReadHalf>,
    shared: &Shared,
) -> Result<Value> {
    shared.notify();
    let mut changed = shared.changed.subscribe();
    loop {
        let current = shared
            .ledger()?
            .get(&job.id)?
            .ok_or_else(|| anyhow!("unknown job"))?;
        match current.state {
            JobState::Completed => {
                return Ok(serde_json::to_value(
                    current
                        .reply
                        .ok_or_else(|| anyhow!("completed job has no reply"))?,
                )?);
            }
            JobState::Abandoned | JobState::Cancelled | JobState::NeedsReconciliation => {
                let reason = match current.state {
                    JobState::Abandoned => "abandoned by operator",
                    JobState::Cancelled => "cancelled",
                    _ => {
                        "interrupted; check for external side effects before taking further action"
                    }
                };
                return Ok(serde_json::to_value(failure(
                    protocol(&job),
                    format!("job {} {reason}", job.id),
                ))?);
            }
            JobState::Running | JobState::Pending => {}
        }
        let mut byte = [0];
        tokio::select! {
            _ = changed.changed() => {}
            read = read.read(&mut byte) => {
                if !matches!(read, Ok(0) | Err(_)) { continue; }
                if !durable { cancel(shared, &job.id)?; }
                bail!("client disconnected");
            }
        }
    }
}

async fn handle(
    value: Value,
    read: &mut BufReader<OwnedReadHalf>,
    shared: &Shared,
) -> Result<Value> {
    if value.get("op").is_none() {
        let mut envelope: JobRequest<AskRequest> = serde_json::from_value(value)?;
        // Validate the actual worker frame, including a generated UUID when no
        // stable ID was supplied. The client cannot set the internal lineage.
        envelope.request.runner_job_id = Some(
            envelope
                .job_id
                .clone()
                .unwrap_or_else(|| uuid::Uuid::nil().to_string()),
        );
        ensure!(
            serde_json::to_vec(&envelope.request)?.len() < MAX_LINE_BYTES as usize,
            "ask exceeds worker wire limit"
        );
        envelope.request.runner_job_id = None;
        let ask = &envelope.request;
        ensure!(
            (daemon::MIN_PROTOCOL_VERSION..=daemon::THREAD_PROTOCOL_VERSION)
                .contains(&ask.protocol),
            "unsupported ask protocol"
        );
        daemon::resolve_home(None, &envelope.assistant)?;
        let job = shared.ledger()?.submit(
            &envelope.assistant,
            ask,
            envelope.job_id.as_deref(),
            envelope.parent_job_id.as_deref(),
        )?;
        return await_reply(job, envelope.job_id.is_some(), read, shared).await;
    }
    let command: Command = serde_json::from_value(value)?;
    match command {
        Command::List => {
            let rows = shared.ledger()?.recent()?;
            Ok(json!({"jobs": rows.iter().map(status).collect::<Vec<_>>() }))
        }
        Command::ApproveHandoff {
            assistant,
            key,
            job_id,
            parent_job_id,
        } => {
            daemon::resolve_home(None, &assistant)?;
            ensure!(
                crate::runner_cli::handoff_job_id(&assistant, &key) == job_id,
                "incorrect handoff job ID"
            );
            let saved_parent = crate::runner_cli::proposal_parent(&assistant, &key).await?;
            ensure!(
                parent_job_id.is_none() || parent_job_id == saved_parent,
                "handoff parent differs from its proposal"
            );
            let job = shared.ledger()?.submit_handoff(
                &assistant,
                &key,
                Some(&job_id),
                saved_parent.as_deref(),
            )?;
            await_reply(job, true, read, shared).await
        }
        command => {
            let id = match command {
                Command::Cancel { job_id } => {
                    cancel(shared, &job_id)?;
                    job_id
                }
                Command::Reconcile { job_id, outcome } => {
                    ensure!(outcome == "abandoned", "outcome must be abandoned");
                    shared.ledger()?.abandon_uncertain(&job_id)?;
                    shared.notify();
                    job_id
                }
                Command::Status { job_id } => job_id,
                _ => unreachable!(),
            };
            let found = shared
                .ledger()?
                .get(&id)?
                .ok_or_else(|| anyhow!("unknown job"))?;
            Ok(status(&found))
        }
    }
}

pub(super) async fn serve(stream: UnixStream, shared: &Shared) -> Result<()> {
    let (read, mut write) = stream.into_split();
    let mut read = BufReader::new(read);
    let mut line = Vec::new();
    tokio::time::timeout(
        Duration::from_secs(10),
        (&mut read).take(MAX_ENVELOPE).read_until(b'\n', &mut line),
    )
    .await??;
    ensure!(
        line.last() == Some(&b'\n'),
        "expected one bounded request line"
    );
    let value: Value = serde_json::from_slice(&line)?;
    let is_ask = value.get("op").is_none()
        || value.get("op").and_then(Value::as_str) == Some("approve_handoff");
    let version = value
        .pointer("/request/protocol")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(daemon::PROTOCOL_VERSION);
    let output = match handle(value, &mut read, shared).await {
        Ok(value) => value,
        Err(e) if is_ask => serde_json::to_value(failure(version, e))?,
        Err(e) => json!({"error": e.to_string()}),
    };
    let mut bytes = serde_json::to_vec(&output)?;
    bytes.push(b'\n');
    write.write_all(&bytes).await?;
    Ok(())
}
