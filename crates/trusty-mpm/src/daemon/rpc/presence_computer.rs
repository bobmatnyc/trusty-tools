//! The `computer_grant` verbs of `mpm.presence.*` (#13963 slice 1).
//!
//! Why: #13963 — the broker asks for one computer-automation grant, the
//! owner approves it on an enrolled device, and the broker takes the
//! approval once. A separate method keeps `mpm.presence.request`
//! (`deny_unknown_fields`) unable to create this kind. The socket cannot
//! tell the broker from another same-uid caller (#13185), so the whole path
//! stays off by default and no verb here can mint any grant.
//! What: `computer.request` (a sealed, daemon-rendered request for a live
//! app pid), `pending` (live requests, without the broker nonce),
//! `computer.take` (the held approval, sealed, once), and the
//! `computer_grant` arms of `approve` / `verify`. Each computer verb checks
//! the gate first: exit 3 with `presence_computer::GATE_OFF` or
//! `GATE_NOT_HTTPS`, nothing written.
//! Test: `presence_computer_tests.rs` beside this file.

use serde::Deserialize;
use serde_json::{Value, json};

use super::{Failure, PresenceService, refused};
use crate::core::presence_computer::{self, ComputerGrant};
use crate::core::presence_key::UNTRUSTED_NOTICE;
use crate::core::presence_request::{self, Kind, Pending};
use crate::core::presence_verify::{Assertion, AssertionVerifier, VerifyEnv};

#[cfg(test)]
#[path = "presence_computer_tests.rs"]
mod tests;

/// `mpm.presence.computer.request` params.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ComputerRequestParams {
    pid: u32,
    start_time: u64,
    app_name: String,
    bundle_id: String,
    tools: Vec<String>,
    ttl_secs: u64,
    broker_nonce: String,
}

/// `mpm.presence.computer.take` params.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TakeParams {
    request_id: String,
    broker_nonce: String,
}

/// The `approve` reply for a computer grant: the rendered fields, never a
/// caller string, labelled with the untrusted notice.
pub(super) fn approve_reply(options: Value, pending: &Pending, grant: &ComputerGrant) -> Value {
    json!({
        "options": options,
        "kind": presence_computer::KIND,
        "computer": grant.shown(pending.pid, pending.start_time),
        "action": pending.action,
        "action_hash": pending.action_hash,
        "notice": UNTRUSTED_NOTICE,
    })
}

/// One `pending` row; the broker nonce is never listed.
fn row(p: &Pending) -> Value {
    match &p.computer {
        Some(grant) => json!({
            "id": p.id, "kind": presence_computer::KIND, "expires": p.expires,
            "computer": grant.shown(p.pid, p.start_time), "action": p.action,
            "action_hash": p.action_hash,
        }),
        None => json!({
            "id": p.id, "kind": "claude", "expires": p.expires, "pid": p.pid,
            "project": p.project, "session": p.session, "action": p.action_label(),
            "action_hash": p.action_hash,
        }),
    }
}

impl PresenceService {
    /// Refuse unless `[presence]` enables computer grants (exit 3).
    pub(super) fn gate(&self) -> Result<(), Failure> {
        self.computer_gate.clone().map_err(|m| (3, m))
    }

    /// Whether `request_id` names a live `computer_grant` request.
    pub(super) fn is_computer(&self, request_id: &str, now: u64) -> bool {
        let (Ok(root), Ok(key)) = (self.root(), self.key()) else {
            return false;
        };
        presence_request::load(root, &key, request_id, now)
            .is_ok_and(|p| p.kind() == Kind::ComputerGrant)
    }

    /// `computer.request`: a sealed request for a live app process.
    ///
    /// Why/What: see the module doc; the pid must run with `start_time`.
    /// Test: `a_computer_grant_round_trips_through_the_service_13963`,
    /// `gate_off_refuses_every_computer_method_13963`.
    pub(super) fn computer_request(&self, p: ComputerRequestParams) -> Result<Value, Failure> {
        self.gate()?;
        if (self.start_time_of)(p.pid) != Some(p.start_time) {
            return Err(refused("no live process has this pid and start time"));
        }
        let grant = ComputerGrant {
            app_name: p.app_name,
            bundle_id: p.bundle_id,
            tools: p.tools,
            ttl_secs: p.ttl_secs,
            broker_nonce: p.broker_nonce,
        };
        let pending = presence_request::create_computer(
            self.root()?,
            &self.key()?,
            (p.pid, p.start_time),
            grant,
            self.ttl,
            (self.now)(),
        )
        .map_err(refused)?;
        Ok(json!({
            "id": pending.id,
            "kind": presence_computer::KIND,
            "expires": pending.expires,
            "action": pending.action,
            "action_hash": pending.action_hash,
            "notice": UNTRUSTED_NOTICE,
        }))
    }

    /// `pending`: every live request; computer rows only while the gate is on.
    ///
    /// Test: `pending_lists_live_requests_without_the_nonce_13963`.
    pub(super) fn pending(&self) -> Result<Value, Failure> {
        let open = self.gate().is_ok();
        let rows: Vec<Value> = presence_request::live(self.root()?, &self.key()?, (self.now)())
            .map_err(refused)?
            .iter()
            .filter(|p| open || p.computer.is_none())
            .map(row)
            .collect();
        Ok(json!({ "pending": rows, "notice": UNTRUSTED_NOTICE }))
    }

    /// The `verify` arm for a computer grant: records one approval, mints
    /// nothing.
    ///
    /// Test: `a_computer_grant_round_trips_through_the_service_13963`.
    pub(super) fn verify_computer(
        &self,
        env: &VerifyEnv<'_>,
        verifier: &dyn AssertionVerifier,
        assertion: &Assertion,
    ) -> Result<Value, Failure> {
        self.gate()?;
        let approval = presence_computer::verify_computer(
            env,
            &self.ceremonies,
            verifier,
            assertion,
            &self.approvals,
        )
        .map_err(refused)?;
        Ok(json!({
            "kind": presence_computer::KIND,
            "request_id": approval.request_id,
            "approved": true,
            "pid": approval.pid,
            "bundle_id": approval.grant.bundle_id,
            "method": approval.method,
        }))
    }

    /// `computer.take`: the held approval, sealed, exactly once.
    ///
    /// Test: `a_computer_grant_round_trips_through_the_service_13963`,
    /// `gate_off_refuses_every_computer_method_13963`.
    pub(super) fn computer_take(&self, p: TakeParams) -> Result<Value, Failure> {
        self.gate()?;
        let root = self.root()?;
        // Read before the take, so no key failure can follow the consume.
        let key = self.key()?;
        let key_fn = || (self.key)();
        let start_fn = |pid| (self.start_time_of)(pid);
        let env = VerifyEnv {
            root,
            key: &key_fn,
            start_time_of: &start_fn,
            now: (self.now)(),
        };
        let approval = self
            .approvals
            .take(&env, &p.request_id, &p.broker_nonce)
            .map_err(refused)?;
        Ok(json!({ "approval": approval.sealed(&key) }))
    }
}
