//! `tm scope grant|revoke|grants`: per-palace grants over the daemon socket
//! (#14699).
//!
//! Why: a PM session lets another session reach a palace that is not its
//! own. The daemon decides who is asking from this process's kernel peer and
//! ancestry, so no flag names the issuer and there is no in-process fallback:
//! with the daemon down nothing is granted.
//! What: [`run`] sends `scope.grant_issue`, `scope.grant_revoke` or
//! `scope.grant_list` to the daemon socket and prints the answer. A refusal
//! prints `tm scope: <message> (<code>)` and fails; a daemon that does not
//! serve the method is named as too old.
//! `worker-seatbelt` (#14843) prints a seatbelt profile and calls no daemon.
//! Test: `cli_parses_every_scope_verb`, `render_grants_prints_one_row_per_grant`,
//! `a_refusal_names_its_code`, `worker_seatbelt_prints_the_profile_of_the_payload_14843`.

use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use trusty_common::uds::send_framed_request;
use trusty_common::uds::server::{CODE_METHOD_NOT_FOUND, JSONRPC_VERSION, RpcError, RpcResponse};
use trusty_mpm::scope::parse_ttl;
use trusty_mpm::scope::wire::{
    IssueResult, ListResult, METHOD_GRANT_ISSUE, METHOD_GRANT_LIST, METHOD_GRANT_REVOKE,
    RevokeResult,
};

use crate::cli::ScopeAction;

#[cfg(test)]
#[path = "scope_tests.rs"]
mod tests;

/// How long one daemon call may take.
const CALL_TIMEOUT: Duration = Duration::from_secs(10);

/// Run `action` against the daemon socket.
///
/// # Errors
///
/// A bad TTL, an unreachable daemon, or the daemon's refusal.
pub(crate) async fn run(action: ScopeAction) -> Result<()> {
    match action {
        ScopeAction::Grant {
            to,
            palace,
            verbs,
            ttl,
        } => {
            let ttl_secs = parse_ttl(&ttl).map_err(|e| anyhow!(e))?;
            let params = json!({"grantee_session_id": to, "target_palace_id": palace,
                "verbs": verbs, "ttl_secs": ttl_secs});
            let out: IssueResult = serde_json::from_value(call(METHOD_GRANT_ISSUE, params).await?)?;
            println!("granted {} (expires {})", out.grant_id, out.expires_at);
        }
        ScopeAction::Revoke { grant_id } => {
            let params = json!({ "grant_id": grant_id });
            let out: RevokeResult =
                serde_json::from_value(call(METHOD_GRANT_REVOKE, params).await?)?;
            println!("revoked {}", out.grant_id);
        }
        ScopeAction::WorkerSeatbelt { settings } => print!("{}", worker_seatbelt(&settings)?),
        ScopeAction::Grants { json } => {
            let raw = call(METHOD_GRANT_LIST, json!({})).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&raw)?);
            } else {
                print!("{}", render_grants(&serde_json::from_value(raw)?));
            }
        }
    }
    Ok(())
}

/// The seatbelt profile of the `--settings` JSON `settings` (#14843); reads
/// no daemon and no file.
///
/// # Errors
///
/// JSON that does not parse, or a payload with no filesystem deny list.
///
/// Test: `worker_seatbelt_prints_the_profile_of_the_payload_14843`.
fn worker_seatbelt(settings: &str) -> Result<String> {
    let payload: Value = serde_json::from_str(settings)
        .map_err(|e| anyhow!("tm scope worker-seatbelt: --settings is not JSON: {e}"))?;
    trusty_mpm::core::worker_sandbox::seatbelt_profile(&payload)
        .map_err(|e| anyhow!("tm scope worker-seatbelt: {e}"))
}

/// One request to the daemon; its `result`, or the refusal as an error.
async fn call(method: &str, params: Value) -> Result<Value> {
    let socket = trusty_common::mpm_rpc::mpm_socket();
    let frame = json!({"jsonrpc": JSONRPC_VERSION, "id": 1, "method": method, "params": params});
    let response: RpcResponse = send_framed_request(&socket, &frame, CALL_TIMEOUT)
        .await
        .map_err(|e| {
            anyhow!(
                "tm scope: cannot reach the daemon at {}: {e}",
                socket.display()
            )
        })?;
    match (response.result, response.error) {
        (_, Some(e)) if e.code == CODE_METHOD_NOT_FOUND => {
            bail!("tm scope: the running daemon predates `tm scope` ({method}); run `tm restart`")
        }
        (_, Some(e)) => bail!(refusal_text(&e)),
        (Some(result), None) => Ok(result),
        (None, None) => {
            bail!("tm scope: the daemon answered {method} with neither result nor error")
        }
    }
}

/// `tm scope: <message> (<code>)` for a refusal frame.
pub(crate) fn refusal_text(e: &RpcError) -> String {
    let code = e
        .data
        .as_ref()
        .and_then(|d| d["error"].as_str())
        .unwrap_or("error");
    format!("tm scope: {} ({code})", e.message)
}

/// One line per grant: id, grantee, palace, verbs, expiry; a note when none.
pub(crate) fn render_grants(list: &ListResult) -> String {
    if list.grants.is_empty() {
        return "no live grants issued by this session\n".to_owned();
    }
    list.grants
        .iter()
        .map(|g| {
            format!(
                "{}  to {}  palace {}  {}  expires {}\n",
                g.grant_id,
                g.grantee_session_id,
                g.target_palace_id,
                g.verbs.join(","),
                g.expires_at
            )
        })
        .collect()
}
