//! Host runner command and adapters for the existing scheduler and approval flow.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

use crate::ask::daemon::{AskReply, MAX_LINE_BYTES, ReplyOutcome};
use crate::handoff::approvals::ApproveStep;

tokio::task_local! {
    static RUNNER_JOB: Option<String>;
}

pub(crate) async fn with_job<F: std::future::Future>(id: Option<String>, work: F) -> F::Output {
    let id = id.filter(|v| !v.is_empty() && v.len() <= 256 && !v.chars().any(char::is_control));
    RUNNER_JOB.scope(id, work).await
}

pub(crate) fn current_job() -> Option<String> {
    RUNNER_JOB.try_with(Clone::clone).ok().flatten()
}

pub(crate) fn configured() -> Result<Option<PathBuf>> {
    let data = crate::ask::daemon::data_dir()?;
    Ok(trusty_common::assistant_runner::configured_socket(&data)?)
}

pub(crate) async fn run(args: &[String]) -> Result<()> {
    const USAGE: &str =
        "ta runner run | list | status <job-id> | cancel <job-id> | abandon <uncertain-job-id>";
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let request = match args.as_slice() {
        ["run"] => return crate::runner::run().await,
        ["abandon", id] => json!({"op":"reconcile","job_id":id,"outcome":"abandoned"}),
        ["list"] => json!({"op":"list"}),
        [op @ ("status" | "cancel"), id] => json!({"op":op,"job_id":id}),
        ["--help" | "-h"] => {
            println!("{USAGE}");
            return Ok(());
        }
        _ => bail!("usage: {USAGE}"),
    };
    let socket = configured()?.unwrap_or(crate::ask::daemon::data_dir()?.join("runner.sock"));
    let result = exchange(&socket, &request).await?;
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}

async fn exchange(path: &Path, request: &Value) -> Result<Value> {
    let mut stream = trusty_common::uds::connect_hardened(path).await?;
    let mut frame = serde_json::to_vec(request)?;
    frame.push(b'\n');
    stream.write_all(&frame).await?;
    let mut response = Vec::new();
    BufReader::new(stream)
        .take(MAX_LINE_BYTES + 1)
        .read_until(b'\n', &mut response)
        .await?;
    anyhow::ensure!(
        response.last() == Some(&b'\n') && response.len() as u64 <= MAX_LINE_BYTES,
        "runner response was truncated or oversized"
    );
    let value: Value = serde_json::from_slice(&response)?;
    if let Some(error) = value.get("error") {
        bail!("runner: {error}");
    }
    Ok(value)
}

/// The scheduler posts through the runner socket, including after a restart.
pub(crate) async fn schedule(socket: PathBuf) -> Result<()> {
    use crate::plan::{
        run::{RESCAN, run_loop},
        tick::DaemonPoster,
    };
    let root = crate::assistants::assistants_root()?;
    let poster = DaemonPoster::for_runner(&socket)?;
    run_loop(&root, &poster, RESCAN, std::future::pending(), |report| {
        for error in &report.errors {
            tracing::warn!(%error, "plan store error");
        }
        for run in &report.runs {
            tracing::info!(plan=%run.id, state=?run.state, "scheduled turn settled");
        }
    })
    .await;
    Ok(())
}

pub(crate) async fn approval(instance: &str, key: &str, yes: bool) -> Result<ApproveStep> {
    use crate::handoff::{
        Clients, StdioArchitect, StdioTm, UdsTc, approvals::approve_step,
        architect::ARCHITECT_MCP_PROGRAM,
    };
    let home = crate::ask::daemon::resolve_home(None, instance)?;
    let tm = StdioTm::new("tm");
    let tc = UdsTc::shared();
    let architect = StdioArchitect::new(ARCHITECT_MCP_PROGRAM);
    let clients = Clients {
        tm: &tm,
        tc: &tc,
        architect: &architect,
    };
    Ok(approve_step(&home, key, yes, clients).await?)
}

pub(crate) async fn approve_handoff(instance: &str, key: &str) -> Result<String> {
    let ApproveStep::Dispatched(report) = approval(instance, key, true).await? else {
        bail!("approved handoff returned a review")
    };
    Ok(serde_json::to_string(&report)?)
}

pub(crate) fn handoff_job_id(instance: &str, key: &str) -> String {
    let name = format!("ta-approved-handoff-v1\0{instance}\0{key}");
    uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_OID, name.as_bytes()).to_string()
}

pub(crate) async fn proposal_parent(instance: &str, key: &str) -> Result<Option<String>> {
    crate::handoff::validate_key(key)?;
    use crate::handoff::approvals::Approvals;
    let home = crate::ask::daemon::resolve_home(None, instance)?;
    let proposal = Approvals::open(&Approvals::path_for(&home))
        .await?
        .proposals()
        .remove(key)
        .context("unknown handoff proposal")?;
    Ok(proposal.parent_job_id)
}

pub(crate) async fn submit_approval(socket: &Path, instance: &str, key: &str) -> Result<String> {
    crate::handoff::validate_key(key)?;
    let id = handoff_job_id(instance, key);
    let response = exchange(
        socket,
        &json!({"op":"approve_handoff","assistant":instance,"key":key,"job_id":id}),
    )
    .await
    .with_context(|| format!("approved handoff job {id}"))?;
    match serde_json::from_value::<AskReply>(response)?.outcome {
        ReplyOutcome::Answer { answer } => Ok(answer),
        ReplyOutcome::Error { message, .. } => bail!("approved handoff job {id}: {message}"),
    }
}
