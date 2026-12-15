//! The agent op `request_access`: the person at the Mac grants a session directly (#13489).
//!
//! Why: the owner ruled that Trusty Computer asks the person at the computer
//! when it needs access; a grant must not travel through the operator CLI or
//! any relay as a code.
//! What: [`Broker::request_access`] parses the request strictly (no key
//! beyond [`AGENT_KEYS`], `ttl` at most [`AGENT_MAX_TTL`], never
//! `allow_sensitive`, `idle_ttl` or `max_actions`), resolves the pid to its
//! real app, runs the same tool and sensitivity check as the operator grant,
//! and refuses a rate-limited request (per session, broker-wide, or inside the
//! cooldown after a refused dialog) or a second open request before any
//! dialog. Closing a connection resets no budget; times age out of the window. Then it shows a [`PromptKind::AgentRequest`] dialog (no broker lock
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
/// Agent dialogs the broker raises inside [`REQUEST_WINDOW`], across every
/// session and connection (#13489: a reconnect gets a new session id).
pub const BROKER_REQUEST_LIMIT: usize = 6;
/// The rate-limit window, seconds (10 minutes).
pub const REQUEST_WINDOW: f64 = 600.0;
/// Seconds after a denied, dismissed or unanswered agent dialog before the next one.
pub const REFUSAL_COOLDOWN: f64 = 60.0;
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

/// Agent dialog times per session and broker-wide, the cooldown, and the one open dialog.
#[derive(Debug, Default)]
pub struct AgentRequests {
    times: HashMap<String, VecDeque<f64>>,
    all: VecDeque<f64>,
    /// No agent dialog before this time (set by a refused dialog).
    cooldown_until: f64,
    /// True while an agent dialog is on screen; a second request is refused.
    pub(crate) open: bool,
}

/// Drop the times at the front of `times` that left the window at `now`.
fn prune(times: &mut VecDeque<f64>, now: f64) {
    while times.front().is_some_and(|t| now - t >= REQUEST_WINDOW) {
        times.pop_front();
    }
}

/// Seconds until the oldest time in `times` leaves the window.
fn retry_in(times: &VecDeque<f64>, now: f64) -> f64 {
    let oldest = times.front().copied().unwrap_or(now);
    (oldest + REQUEST_WINDOW - now).max(0.0).ceil()
}

impl AgentRequests {
    /// Count one dialog for `session` at `now`, or say why none may show.
    ///
    /// Why: a reconnect gets a new session id, so the per-session budget alone
    /// lets an agent prompt without end (#13489 review); the broker-wide budget
    /// and the cooldown hold across connections.
    /// What: prunes by window age only (no session is ever forgotten early, and
    /// emptied sessions are dropped, so memory stays bounded by the window);
    /// refuses inside the cooldown, at [`BROKER_REQUEST_LIMIT`] and at
    /// [`REQUEST_LIMIT`] for the session; else records `now` in both.
    /// Postcondition on `Ok`: at most [`BROKER_REQUEST_LIMIT`] broker-wide and
    /// [`REQUEST_LIMIT`] session times lie in the window.
    /// Test: `reconnect_does_not_reset_the_budget`, `broker_wide_cap_holds_across_sessions`,
    /// `refused_dialog_starts_a_cooldown`.
    pub(crate) fn admit(&mut self, session: &str, now: f64) -> Result<(), String> {
        prune(&mut self.all, now);
        self.times.retain(|_, t| {
            prune(t, now);
            !t.is_empty()
        });
        if now < self.cooldown_until {
            let wait = (self.cooldown_until - now).ceil();
            return Err(format!(
                "the last access dialog was refused; retry in {wait} s"
            ));
        }
        if self.all.len() >= BROKER_REQUEST_LIMIT {
            let wait = retry_in(&self.all, now);
            return Err(format!(
                "{BROKER_REQUEST_LIMIT} agent dialogs per {REQUEST_WINDOW} s; retry in {wait} s"
            ));
        }
        if let Some(times) = self.times.get(session)
            && times.len() >= REQUEST_LIMIT
        {
            let wait = retry_in(times, now);
            return Err(format!(
                "{REQUEST_LIMIT} requests per session per {REQUEST_WINDOW} s; retry in {wait} s"
            ));
        }
        self.times
            .entry(session.to_owned())
            .or_default()
            .push_back(now);
        self.all.push_back(now);
        Ok(())
    }

    /// A dialog was denied, dismissed or left unanswered at `now`: start the cooldown.
    pub(crate) fn refused(&mut self, now: f64) {
        self.cooldown_until = now + REFUSAL_COOLDOWN;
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
    /// dialog is open) and `rate_limited` ([`AgentRequests::admit`]). After it:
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
            if let Err(detail) = inner.consent.agent.admit(&ctx.session, now) {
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
            // #13489: a person who said no is not asked again at once.
            if matches!(
                code,
                "access_denied" | "access_dismissed" | "access_timeout"
            ) {
                inner.consent.agent.refused(now);
            }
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
