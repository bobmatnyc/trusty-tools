//! Spawning one configured MCP server, in isolation (#5428).
//!
//! Why: a task run may have several connectors configured and exactly one of
//! them broken — a typo'd command, a server that hangs on `initialize`, a
//! binary that exits immediately. None of that may abort the run or the other
//! servers, so every connection attempt is independently bounded and every
//! failure is a value, never an error that propagates.
//! What: [`connect`] spawns the child through the SHARED
//! `trusty_common::stdio_mcp_client::StdioMcpClient` (never a bespoke
//! transport), runs the handshake and `tools/list` under one
//! [`HANDSHAKE_TIMEOUT`], and returns either the live client plus its tools or
//! a one-line reason. A remote transport is refused here with the same shape,
//! because "slice 1 does not speak HTTP" is a status, not a fault.
//! Test: `super::tests::spawn_tests`, `mcp_loader_e2e::spawn_failure_isolates_the_healthy_server`.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures_util::stream::{FuturesUnordered, StreamExt};
use tokio::sync::Mutex;
use tokio::time::timeout;
use trusty_common::stdio_mcp_client::{McpTool, StdioMcpClient};
use trusty_mcp::config::{McpServerConfig, McpTransport};

/// Wall-clock bound on one server's whole startup: handshake plus `tools/list`.
///
/// Why: `StdioMcpClient` bounds each REQUEST at 30s, which is far too long to
/// wait at task startup and, with two requests, twice as long again. A server
/// that cannot introduce itself in ten seconds is not one this run should
/// block on.
/// Test: `super::tests::spawn_tests::handshake_timeout_is_ten_seconds`.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// `clientInfo.name` advertised during the MCP handshake.
const CLIENT_NAME: &str = "trusty-code";

/// A live server: its client handle and the tools it advertised.
///
/// What: the client is already behind the `Arc<Mutex<_>>` every
/// [`super::tool::McpBridgeTool`] for this server shares, because that shared
/// handle is also what keeps the child process alive.
pub struct Connected {
    /// The shared, live client.
    pub client: Arc<Mutex<StdioMcpClient>>,
    /// Everything `tools/list` advertised.
    pub tools: Vec<McpTool>,
}

/// Spawn one server and discover its tools, or say why not.
///
/// Why: the isolation boundary. Every failure mode — an unsupported transport,
/// a command that does not exist, a handshake that times out, a server that
/// will not list its tools — comes back as `Err(reason)` for the caller to
/// record as a per-server status, so one bad entry costs exactly itself.
/// What: stdio only. The child leads its own process group (#11650), so
/// dropping the client kills a wrapper command's grandchildren too. `env` is
/// overlaid on the inherited environment through `spawn_grouped_with_env`; its VALUES are never logged, here or in the returned
/// reason, because they are credentials.
/// Test: `super::tests::spawn_tests::a_remote_transport_is_refused_with_a_reason`,
/// `super::tests::spawn_tests::a_missing_binary_is_refused_with_a_reason`,
/// `super::tests::spawn_tests::a_wrapper_grandchild_dies_with_the_client`,
/// `mcp_loader_e2e::spawn_failure_isolates_the_healthy_server`.
pub async fn connect(server: &McpServerConfig) -> Result<Connected, String> {
    connect_within(server, HANDSHAKE_TIMEOUT).await
}

/// [`connect`] with the startup bound supplied.
///
/// Why: a test that proves the per-server bound is real — that a hung server
/// costs one timeout, not one per sibling — cannot afford to wait
/// [`HANDSHAKE_TIMEOUT`] to do it. Injecting the bound keeps the proof to a
/// second or two without weakening what production uses.
/// Test: `mcp_loader_e2e::a_hung_server_does_not_serialise_its_siblings`.
pub async fn connect_within(
    server: &McpServerConfig,
    budget: Duration,
) -> Result<Connected, String> {
    let McpTransport::Stdio { command, args, env } = &server.transport else {
        return Err(super::REMOTE_UNSUPPORTED.to_string());
    };

    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let envs: HashMap<String, String> = env.clone().into_iter().collect();
    // #11650: own process group, so a wrapper's (`npx`, `uvx`) grandchild
    // dies with the client.
    let mut client = StdioMcpClient::spawn_grouped_with_env(command, &arg_refs, CLIENT_NAME, &envs)
        .await
        .map_err(|e| format!("could not start {command:?}: {e}"))?;

    let tools = match timeout(budget, handshake(&mut client)).await {
        Ok(Ok(tools)) => tools,
        Ok(Err(reason)) => return Err(reason),
        // Dropping `client` here kills the child (`kill_on_drop` plus its own
        // `Drop`), so a hung server does not outlive the attempt to use it.
        Err(_) => {
            return Err(format!(
                "did not finish the MCP handshake within {}s",
                budget.as_secs()
            ));
        }
    };

    tracing::info!(
        server = %server.name,
        command = %command,
        tools = tools.len(),
        "mcp: server connected",
    );
    Ok(Connected {
        client: Arc::new(Mutex::new(client)),
        tools,
    })
}

/// Connect every server concurrently; results come back in input order.
///
/// Why: #12655 — `None` waits for every server, so one server that never
/// answers holds the caller for the whole `budget` (10 s in production). The
/// ask sent no model request until then, even with its other servers ready.
/// What: `grace` `None` is `join_all` over [`connect_within`]. With `Some`, the
/// wait ends `grace` after the first server connects; a server still starting
/// then is dropped (its child is killed) and reported as an `Err` naming the
/// grace. Before any server connects, only `budget` bounds the wait, so a set
/// that is all slow is waited for as before.
/// Test: `super::tests::set_tests::a_server_silent_past_the_grace_is_reported_with_a_reason`;
/// the ask-level timing is `a_wedged_server_does_not_hold_the_first_request`
/// (trusty-assistants).
pub async fn connect_all(
    servers: &[&McpServerConfig],
    budget: Duration,
    grace: Option<Duration>,
) -> Vec<Result<Connected, String>> {
    let Some(grace) = grace else {
        return futures_util::future::join_all(
            servers.iter().map(|server| connect_within(server, budget)),
        )
        .await;
    };
    let mut pending: FuturesUnordered<_> = servers
        .iter()
        .enumerate()
        .map(|(index, server)| async move { (index, connect_within(server, budget).await) })
        .collect();
    let mut outcomes: Vec<Option<Result<Connected, String>>> =
        servers.iter().map(|_| None).collect();
    let mut deadline: Option<tokio::time::Instant> = None;
    loop {
        let next = match deadline {
            None => pending.next().await,
            Some(at) => match tokio::time::timeout_at(at, pending.next()).await {
                Ok(next) => next,
                Err(_) => break,
            },
        };
        let Some((index, outcome)) = next else { break };
        if deadline.is_none() && outcome.is_ok() {
            deadline = Some(tokio::time::Instant::now() + grace);
        }
        outcomes[index] = Some(outcome);
    }
    // Dropping the unfinished attempts drops their clients, which kills the
    // children still starting.
    drop(pending);
    outcomes
        .into_iter()
        .map(|outcome| outcome.unwrap_or_else(|| Err(left_out_reason(grace))))
        .collect()
}

/// The reason a server still starting after the grace is left out (#12655).
/// Test: `super::tests::set_tests::a_server_silent_past_the_grace_is_reported_with_a_reason`.
pub(crate) fn left_out_reason(grace: Duration) -> String {
    format!(
        "still starting {}s after the first server was ready; left out of this run",
        grace.as_secs_f32()
    )
}

/// `initialize` then `tools/list`, as one bounded unit.
///
/// Why: both are startup, and a server that handshakes but will not list its
/// tools contributes nothing — so one timeout covers the pair rather than
/// letting a slow server spend the budget twice.
/// Test: covered through [`connect`].
async fn handshake(client: &mut StdioMcpClient) -> Result<Vec<McpTool>, String> {
    client
        .initialize()
        .await
        .map_err(|e| format!("the MCP handshake failed: {e}"))?;
    client
        .list_tools()
        .await
        .map_err(|e| format!("tools/list failed: {e}"))
}
