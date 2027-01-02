//! The handover to a person and the grant pause (#13166).
//!
//! Why: at a sign-in or a captcha the agent must stop and let the person act,
//! and the person's time must neither expire the grant nor leave the agent
//! able to act, or read, while they type (fixture T7).
//! What: agent op `handover {grant_id, reason?}` on `agent.sock` pauses a live
//! grant whose lease this session holds: the pause is written to
//! `grants.json` first, then audited. While paused, every `call` and
//! `refresh` on the grant is refused `grant_paused`, the grant's idle TTL does
//! not run ([`Grant::dead_reason`](crate::grants::Grant::dead_reason)) and the
//! lease holder is not idle-expired (`Inner::tick`). The absolute expiry still
//! runs, so a pause never extends a grant. Operator op `resume {grant_id}` on
//! `operator.sock` only is audited first, then clears the pause and restarts
//! the idle clocks of the grant and its lease claim; `abort` ends a paused
//! grant as any other.
//! Test: `tests/handover.rs`.

use serde_json::{Map, Value, json};

use crate::broker::{Ctx, Inner};
use crate::launcher::Launcher;

/// The longest handover reason, in characters.
pub const MAX_REASON_CHARS: usize = 200;
/// The keys a `handover` request may carry.
const HANDOVER_KEYS: [&str; 4] = ["op", "grant_id", "reason", "request_id"];

/// The checked reason of a `handover` request, or the bad-request detail.
///
/// Why: the pinned stack enforces no schema, so the broker refuses any key or
/// value it does not expect (fail closed).
/// Test: `handover_arguments_are_checked`.
pub fn handover_reason(req: &Map<String, Value>) -> Result<Option<&str>, String> {
    if let Some(extra) = req.keys().find(|k| !HANDOVER_KEYS.contains(&k.as_str())) {
        return Err(format!("{extra} is not allowed"));
    }
    let Some(reason) = req.get("reason") else {
        return Ok(None);
    };
    match reason.as_str() {
        Some(r) if r.chars().count() <= MAX_REASON_CHARS && !r.chars().any(char::is_control) => {
            Ok(Some(r))
        }
        _ => Err(format!(
            "reason must be text of at most {MAX_REASON_CHARS} characters, no control characters"
        )),
    }
}

impl<L: Launcher> Inner<L> {
    /// True when the lease holder's grant is paused (its lease does not idle-expire).
    pub(crate) fn holder_paused(&self) -> bool {
        self.lease
            .holder()
            .and_then(|h| self.grants.get(&h.grant))
            .is_some_and(|g| g.paused)
    }

    /// Agent op `handover {grant_id, reason?}`: pause the grant for a person.
    ///
    /// Postcondition on `ok`: the grant is paused in memory and in
    /// `grants.json`. A failed audit answers `audit_failed` and the grant
    /// stays paused.
    /// Test: `handover_pauses_every_call_until_the_operator_resumes`,
    /// `handover_arguments_are_checked`.
    pub(crate) fn handover(
        &mut self,
        req: &Map<String, Value>,
        mut rec: Map<String, Value>,
        ctx: &Ctx,
        now: f64,
    ) -> Value {
        let reason = match handover_reason(req) {
            Ok(r) => r,
            Err(detail) => return self.refuse(rec, "bad_request", &detail),
        };
        let Some(id) = req.get("grant_id").and_then(Value::as_str) else {
            return self.refuse(rec, "grant_required", "a handover needs a grant_id");
        };
        rec.insert("grant".into(), json!(id));
        if let Some(r) = reason {
            rec.insert("reason".into(), json!(r));
        }
        if !self.consent.bound(&ctx.session, id) {
            return self.refuse(rec, "grant_not_bound", "redeem the operator's code first");
        }
        let paused = match self.grants.live(id, now) {
            Ok(g) => g.paused,
            Err(e) => return self.refuse(rec, e.code(), &e.to_string()),
        };
        if paused {
            return self.refuse(rec, "grant_paused", "already handed over; wait for resume");
        }
        if let Err(e) = self.lease.check(&ctx.session, id, now) {
            return self.refuse(rec, e.code(), &e.to_string());
        }
        if let Err(e) = self.grants.set_paused(id, true) {
            return self.refuse(rec, e.code(), &e.to_string());
        }
        self.audited(
            rec,
            json!({"ok": true, "result": {"grant": id, "paused": true,
                "next": "the person acts; the operator runs `trusty-computer resume <grant-id>`"}}),
        )
    }

    /// Operator op `resume {grant_id}`: end a handover pause.
    ///
    /// What: refuses an unknown, dead or aborted grant with its own code and a
    /// grant that is not paused `not_paused`. The audit line is written before
    /// the pause is cleared, so a failed audit leaves the grant paused. Then
    /// the idle clocks of the grant and of its lease claim restart at `now`.
    /// Test: `handover_pauses_every_call_until_the_operator_resumes`,
    /// `resume_audit_failure_leaves_the_grant_paused`.
    pub(crate) fn resume(&mut self, id: &str, mut rec: Map<String, Value>, now: f64) -> Value {
        if id.is_empty() {
            return self.refuse(rec, "grant_required", "resume needs a grant_id");
        }
        rec.insert("grant".into(), json!(id));
        let paused = match self.grants.live(id, now) {
            Ok(g) => g.paused,
            Err(e) => return self.refuse(rec, e.code(), &e.to_string()),
        };
        if !paused {
            return self.refuse(rec, "not_paused", "the grant is not handed over");
        }
        if let Err(e) = self.audit.write(&rec) {
            return crate::broker::refusal("audit_failed", &e.to_string());
        }
        if let Err(e) = self.grants.set_paused(id, false) {
            return self.refuse(rec, e.code(), &e.to_string());
        }
        self.grants.touch(id, now);
        let holder = self.lease.holder().filter(|h| h.grant == id).cloned();
        if let Some(h) = holder {
            let _ = self.lease.check(&h.session, id, now);
        }
        json!({"ok": true, "result": {"grant": id, "paused": false}})
    }
}
