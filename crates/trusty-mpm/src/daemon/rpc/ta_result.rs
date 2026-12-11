//! `mpm.channels.result.send` on the daemon socket (#13316 S1).
//!
//! Why: the method is socket-only (#13316 ruling): HTTP carries no kernel
//! peer, so no HTTP route exists for it, not even a refusing one. Its caller
//! must be the proven `ta ask-daemon` (`ta_caller_proof`).
//! What: [`register`] mounts [`RESULT_SEND_METHOD`]; the handler reads the
//! kernel peer for this dispatch, then on the blocking pool runs
//! `ta_caller_proof::prove` and `channels::result_send::result_send` over
//! [`DaemonResultEnv`]. A refusal is a JSON-RPC error whose code follows
//! `rpc_code_for_status` and whose `data` carries `error` (the closed
//! `ERROR_CODES` name) and `retryable`; the caller branches on `data.error`.
//! The proof shows which program held the connecting pid, not who wrote the
//! request; that gap is accepted (see `result_send`'s module doc).
//! Test: `ta_result_tests.rs`.

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::Value;
use trusty_channels::policy::{Channel, Route};
use trusty_common::credentials::Secret;
use trusty_common::uds::server::{RpcError, RpcRouter, request_peer};

use crate::channels::audit_log::ChannelAudit;
use crate::channels::result_ledger::{LedgerSession, ResultLedger, results_path};
use crate::channels::result_send::{
    RESULT_KIND, RESULT_SEND_METHOD, ResultEnv, ResultError, ResultSent, pick_destination,
    result_send,
};
use crate::channels::slack_bot::{self, Posted, SendFailure, SlackBot};
use crate::channels::snapshot::{Refusal, SnapshotDeny};
use crate::daemon::error::rpc_code_for_status;
use crate::daemon::services::ta_caller_proof::{self, ProvenTa, TaCaller, TaPeer};
use crate::daemon::state::DaemonState;

#[cfg(test)]
#[path = "ta_result_tests.rs"]
mod tests;

/// Every method this module registers.
pub const METHODS: &[&str] = &[RESULT_SEND_METHOD];

/// Mount [`RESULT_SEND_METHOD`] on `router`.
///
/// Test: `the_result_method_is_served_on_the_socket_router`,
/// `the_result_method_has_no_http_route`.
pub fn register(router: RpcRouter, state: &Arc<DaemonState>) -> RpcRouter {
    let held = Arc::clone(state);
    router.typed::<Value, ResultSent, _, _>(RESULT_SEND_METHOD, move |params| {
        let state = Arc::clone(&held);
        async move {
            // #13316: the kernel's peer for this dispatch, never a param.
            let peer = TaPeer::from_socket(request_peer());
            result_send_op(&state, peer, params).await.map_err(to_rpc)
        }
    })
}

/// The JSON-RPC error for `e`: its status's code, its message, its `data`.
///
/// Test: `a_refusal_carries_its_name_in_data`.
pub fn to_rpc(e: ResultError) -> RpcError {
    RpcError::new(rpc_code_for_status(e.status()), e.to_string()).with_data(e.data())
}

/// Prove `peer`, then send `params` for it, on the blocking pool.
///
/// What: no home is `caller_unproven` (the pin registry is unresolved). A
/// task that does not finish is `send_outcome_unknown`: a `pending` row may
/// stand, so a retry never reposts blind.
/// Test: `an_http_or_pidless_peer_is_caller_unproven_over_the_method`.
pub async fn result_send_op(
    state: &Arc<DaemonState>,
    peer: TaPeer,
    params: Value,
) -> Result<ResultSent, ResultError> {
    let home = state.user_home();
    let env = DaemonResultEnv {
        state: Arc::clone(state),
        home,
        bot: SlackBot::production(),
        proven: None,
    };
    tokio::task::spawn_blocking(move || {
        let mut env = env;
        let caller = prove(env.home.as_deref(), peer).map(|proven| {
            env.proven = Some(proven);
            // #13316: the registry names `ta` only, so the role is the key scope.
            "ta".to_owned()
        });
        result_send(&env, caller, params)
    })
    .await
    .unwrap_or_else(|e| {
        Err(ResultError::SendOutcomeUnknown(format!(
            "task aborted: {e}"
        )))
    })
}

/// The proven `ta`, or the refusal's text. Blocking.
fn prove(home: Option<&std::path::Path>, peer: TaPeer) -> Result<ProvenTa, String> {
    let Some(home) = home else {
        tracing::warn!("ta caller unproven (#13316): no home, so no pin registry");
        return Err("no home directory, so no ta caller registry".to_owned());
    };
    match ta_caller_proof::prove(home, peer) {
        TaCaller::Proven(proven) => Ok(proven),
        TaCaller::Unproven(refusal) => {
            Err(format!("{}: {}", refusal.reason.code(), refusal.detail))
        }
    }
}

/// The daemon's [`ResultEnv`]: its caller proof, ledger, policy snapshot,
/// host ceiling, credential registry, Slack bot and channel audit.
struct DaemonResultEnv {
    state: Arc<DaemonState>,
    home: Option<PathBuf>,
    bot: SlackBot,
    proven: Option<ProvenTa>,
}

impl ResultEnv for DaemonResultEnv {
    fn recheck(&self) -> Result<(), String> {
        let proven = self.proven.as_ref().ok_or("no proven caller to recheck")?;
        match ta_caller_proof::recheck(proven) {
            TaCaller::Proven(_) => Ok(()),
            TaCaller::Unproven(refusal) => {
                Err(format!("{}: {}", refusal.reason.code(), refusal.detail))
            }
        }
    }

    fn ledger(&self) -> Result<Box<dyn LedgerSession + '_>, String> {
        let home = self
            .home
            .as_deref()
            .ok_or("no home directory for the ledger")?;
        let session = ResultLedger::at(results_path(home))
            .session()
            .map_err(|e| e.to_string())?;
        Ok(Box::new(session))
    }

    fn destination(&self) -> Result<Route, String> {
        let snapshot = self.state.channel_policy();
        let report = snapshot
            .current()
            .map_err(|d| snapshot_code(d).to_owned())?;
        let route = pick_destination(report.policy.routes())?;
        // #13316: the one egress rule every daemon send passes.
        snapshot
            .check_egress(Channel::Slack, route.recipient(), RESULT_KIND)
            .map_err(|refusal| match refusal {
                Refusal::Policy(reason) => reason.as_str().to_owned(),
                Refusal::Snapshot(deny) => snapshot_code(deny).to_owned(),
            })
    }

    fn bot_ref(&self) -> Result<String, String> {
        slack_bot::bot_ref(self.home.as_deref())
    }

    fn bot_token(&self, bot_ref: &str) -> Result<Secret<String>, String> {
        slack_bot::resolve_bot_token(bot_ref)
    }

    fn post(
        &self,
        token: &Secret<String>,
        recipient: &str,
        text: &str,
    ) -> Result<Posted, SendFailure> {
        self.bot.post_result(token, recipient, text)
    }

    fn audit(&self, to: &str, reason: &'static str) -> Result<(), String> {
        ChannelAudit::for_home(self.home.as_deref())
            .send_refused(Channel::Slack, to, RESULT_KIND, reason)
            .map_err(|e| e.to_string())
    }
}

/// The audit code of a snapshot refusal.
fn snapshot_code(deny: SnapshotDeny) -> &'static str {
    match deny {
        SnapshotDeny::NeverLoaded => "snapshot_never_loaded",
        SnapshotDeny::Stale { .. } => "snapshot_stale",
        SnapshotDeny::Denied => "snapshot_denied",
        SnapshotDeny::Poisoned => "snapshot_poisoned",
    }
}
