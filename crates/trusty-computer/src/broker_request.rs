//! The agent op `request_access`: the person at the Mac grants a session directly (#13489).
//!
//! Why: the owner ruled that Trusty Computer asks the person at the computer
//! when it needs access; a grant must not travel through the operator CLI or
//! any relay as a code.
//! What: [`Broker::request_access`] parses the request strictly (no key
//! beyond [`AGENT_KEYS`], `ttl` at most [`AGENT_MAX_TTL`], never
//! `allow_sensitive`, `idle_ttl` or `max_actions`), resolves the pid to its
//! real app, runs the same tool and sensitivity check as the operator grant,
//! and refuses a rate-limited session or a second open request before any
//! dialog. Then it shows a [`PromptKind::AgentRequest`] dialog (no broker lock
//! held, no code) naming the session, app, pid, window, duration and tools.
//! Allow mints the grant, binds it to the session and asks for the lease.
//! Deny, a timeout, a dismissal and a failed helper each answer their own
//! code and mint nothing.
//! Test: `tests/agent_access_request.rs`.

use std::collections::{HashMap, VecDeque};

use serde_json::{Map, Value, json};

use crate::app_identity::check_same;
use crate::broker::{Broker, Ctx, Inner, base};
use crate::broker_operator::{GrantRequest, grant_view};
use crate::consent::{self, DialogOutcome, Prompt, PromptKind};
use crate::grants::{DEFAULT_TTL, Grants, OperatorMint};
use crate::launcher::Launcher;

/// Dialogs one session may raise inside [`REQUEST_WINDOW`].
pub const REQUEST_LIMIT: usize = 3;
/// The rate-limit window, seconds (10 minutes).
pub const REQUEST_WINDOW: f64 = 600.0;
/// The longest grant an agent may ask for: the operator default, 30 minutes.
pub const AGENT_MAX_TTL: f64 = DEFAULT_TTL;
/// The keys an agent request may carry; any other refuses `bad_request`.
pub const AGENT_KEYS: [&str; 7] = [
    "op",
    "request_id",
    "bundle_id",
    "pid",
    "window_id",
    "ttl",
    "tools",
];

/// Per-session dialog times and the one open agent dialog.
#[derive(Debug, Default)]
pub struct AgentRequests {
    times: HashMap<String, VecDeque<f64>>,
    /// True while an agent dialog is on screen; a second request is refused.
    pub(crate) open: bool,
}

impl AgentRequests {
    /// Count one dialog for `session` at `now`, or answer the seconds until one is allowed.
    ///
    /// Postcondition on `Ok`: the session has at most [`REQUEST_LIMIT`] times in the window.
    pub(crate) fn admit(&mut self, session: &str, now: f64) -> Result<(), f64> {
        let times = self.times.entry(session.to_owned()).or_default();
        while times.front().is_some_and(|t| now - t >= REQUEST_WINDOW) {
            times.pop_front();
        }
        if times.len() >= REQUEST_LIMIT {
            let oldest = times.front().copied().unwrap_or(now);
            return Err((oldest + REQUEST_WINDOW - now).max(0.0).ceil());
        }
        times.push_back(now);
        Ok(())
    }

    /// Forget a closed session.
    pub(crate) fn forget(&mut self, session: &str) {
        self.times.remove(session);
    }
}

/// Parse an agent request; `Err` is `(code, detail)`.
///
/// Why: the agent path must never ask for more than the operator path gives
/// by default (#13489 constraint): no sensitive app, no longer TTL, no other
/// idle TTL or action cap.
/// Test: `agent_request_cannot_widen_the_operator_grant`.
pub fn parse_agent_request(
    req: &Map<String, Value>,
) -> Result<GrantRequest, (&'static str, String)> {
    if let Some(key) = req.keys().find(|k| !AGENT_KEYS.contains(&k.as_str())) {
        return Err(("bad_request", format!("request_access takes no {key}")));
    }
    let parsed = GrantRequest::from_json(req)?;
    if !(parsed.ttl.is_finite() && parsed.ttl > 0.0 && parsed.ttl <= AGENT_MAX_TTL) {
        let detail = format!("ttl must be 1 to {AGENT_MAX_TTL} seconds");
        return Err(("bad_ttl", detail));
    }
    Ok(parsed)
}

impl<L: Launcher> Broker<L> {
    /// Agent op `request_access`: ask the person at the Mac, mint on Allow.
    ///
    /// Why: the owner ruling of #13489; no code is shown, typed or relayed.
    /// What: refusals before the dialog: `bad_request`, `bad_bundle`,
    /// `bad_ttl`, `bad_tool`, `sensitive_app`, `app_unresolved`,
    /// `bundle_mismatch`, `locked_out`, `request_pending` (another agent
    /// dialog is open) and `rate_limited` (more than [`REQUEST_LIMIT`]
    /// dialogs in [`REQUEST_WINDOW`] for the session). After it:
    /// `access_denied`, `access_timeout`, `access_dismissed`, `access_failed`,
    /// `locked_out` (a lockout during the dialog) and `app_changed`. Allow
    /// answers the grant view and the `connect` reply for the new grant.
    /// Test: `allow_grants_the_session_without_a_code`, `refusals_are_distinct_and_mint_nothing`,
    /// `rate_limit_raises_no_dialog`, `dialog_names_session_app_window_and_duration`.
    pub(crate) fn request_access(&self, req: &Map<String, Value>, ctx: &Ctx) -> Value {
        let mut rec = base(ctx, "request_access");
        if let Some(rid) = req.get("request_id") {
            rec.insert("request_id".into(), rid.clone());
        }
        let mut parsed = match parse_agent_request(req) {
            Ok(p) => p,
            Err((code, detail)) => return self.lock().refuse(rec, code, &detail),
        };
        rec.insert("bundle_id".into(), json!(parsed.bundle_id));
        let app = match self.resolver().resolve(parsed.scope.pid) {
            Ok(app) => app,
            Err(e) => return self.lock().refuse(rec, "app_unresolved", &e),
        };
        if app.bundle_id != parsed.bundle_id {
            let detail = format!("pid {} is {}", parsed.scope.pid, app.bundle_id);
            return self.lock().refuse(rec, "bundle_mismatch", &detail);
        }
        parsed.started_us = app.started_us;
        // #13489: the operator grant's own check; allow_sensitive is never set here.
        let tools = match Grants::check(&OperatorMint::consented(parsed.clone())) {
            Ok(t) => t,
            Err(e) => return self.lock().refuse(rec, e.code(), &e.to_string()),
        };
        let prompt = {
            let now = self.now();
            let mut inner = self.lock();
            if inner.consent.locked_down {
                return inner.refuse(rec, "locked_out", "the operator locked the broker out");
            }
            if inner.consent.agent.open {
                return inner.refuse(rec, "request_pending", "another access dialog is open");
            }
            if let Err(wait) = inner.consent.agent.admit(&ctx.session, now) {
                let detail =
                    format!("{REQUEST_LIMIT} requests per {REQUEST_WINDOW} s; retry in {wait} s");
                return inner.refuse(rec, "rate_limited", &detail);
            }
            inner.consent.agent.open = true;
            Prompt {
                kind: PromptKind::AgentRequest,
                bundle_id: app.bundle_id,
                app_name: app.name,
                pid: parsed.scope.pid,
                tools: tools.into_iter().collect(),
                ttl_secs: parsed.ttl as u64,
                code: String::new(),
                session: ctx.session.clone(),
                window_id: parsed.scope.window_id,
            }
        };
        let outcome = consent::ask(self.dialog(), prompt, self.dialog_timeout());
        let now = self.now();
        let mut inner = self.lock();
        inner.consent.agent.open = false;
        let refused = match outcome {
            DialogOutcome::Confirmed => None,
            DialogOutcome::Denied => {
                Some(("access_denied", "the person at the Mac denied it".into()))
            }
            DialogOutcome::TimedOut => Some(("access_timeout", "no answer in the dialog".into())),
            DialogOutcome::Dismissed => Some(("access_dismissed", "the dialog was closed".into())),
            DialogOutcome::Failed(e) => Some(("access_failed", e)),
        };
        if let Some((code, detail)) = refused {
            return inner.refuse(rec, code, &detail);
        }
        // #13489: a lockout during the dialog wins over the Allow.
        if inner.consent.locked_down {
            return inner.refuse(rec, "locked_out", "the operator locked the broker out");
        }
        inner.grant_agent(parsed, rec, ctx, now)
    }
}

impl<L: Launcher> Inner<L> {
    /// Mint the allowed request, bind it to the session, audit, then connect.
    ///
    /// A failed `request_access` audit line revokes the grant and unbinds it.
    fn grant_agent(
        &mut self,
        req: GrantRequest,
        mut rec: Map<String, Value>,
        ctx: &Ctx,
        now: f64,
    ) -> Value {
        rec.insert("dialog".into(), json!("allowed"));
        let (pid, bundle) = (req.scope.pid, req.bundle_id.clone());
        if let Err(e) = check_same(&*self.resolver, pid, &bundle, req.started_us) {
            return self.refuse(rec, "app_changed", &e);
        }
        let grant = match self.mint(OperatorMint::consented(req), now) {
            Ok(g) => g,
            Err(reply) => return reply,
        };
        self.consent.bind(&ctx.session, &grant.id);
        rec.insert("grant".into(), json!(grant.id));
        if let Err(e) = self.audit.write(&rec) {
            let _ = self.grants.revoke(&grant.id);
            self.consent.unbind_grant(&ctx.session, &grant.id);
            return crate::broker::refusal("audit_failed", &e.to_string());
        }
        self.tick(now, ctx);
        let mut connect_req = Map::new();
        connect_req.insert("grant_id".into(), json!(grant.id));
        let connect = self.connect(&connect_req, base(ctx, "connect"), ctx, now);
        json!({"ok": true, "result": {"grant": grant.id, "view": grant_view(&grant, now),
            "connect": connect}})
    }
}
