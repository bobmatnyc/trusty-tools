//! The bounded re-check of a drag a system notification covers (#11813).
//!
//! Why: a macOS notification banner sits above every app window, so the
//! window-on-top gate refuses every drag under it, and the agent cannot clear
//! it: focusing does not move it, and the banner belongs to a process outside
//! the grant (dismissing it is not the agent's to do). Most banners clear in
//! about 5 s; an alert stays until someone dismisses it.
//! What: [`Broker::call_waiting`] runs a call; while the reply is
//! [`NOTIFICATION`] and the [`NotificationWait`] budget allows, it releases
//! the broker lock, sleeps one poll, re-locks and runs the whole call again,
//! so every gate (grant, lease, frame, window order) is checked afresh and the
//! drag is sent only on a clear read. A lockout, a revoke or a lost lease
//! during the wait ends it with that refusal. Every attempt is audited like
//! any refusal, with `notification_retry`; the last reply carries `waited_ms`.
//! Test: `notification_that_clears_lets_the_same_drag_reach_the_driver`,
//! `notification_that_persists_is_refused_for_an_operator`,
//! `operator_revoke_ends_a_notification_wait`.

use std::sync::MutexGuard;
use std::time::Instant;

use serde_json::{Map, Value, json};

use crate::broker::{Broker, Ctx, Inner};
use crate::launcher::Launcher;
use crate::window_order::{NOTIFICATION, NotificationWait};

impl<L: Launcher> Broker<L> {
    /// Re-check a drag a notification covers for at most `wait.total` (tests shrink it).
    pub fn set_notification_wait(&self, wait: NotificationWait) {
        self.lock().notification_wait = wait;
    }

    /// Run `call`, re-running it while a system notification covers the drag.
    ///
    /// Postcondition: the driver is called only by an attempt whose own
    /// window-order read found no cover; the lock is not held while sleeping;
    /// the pauses add up to at most `notification_wait.total`.
    /// Test: `notification_that_clears_lets_the_same_drag_reach_the_driver`,
    /// `notification_that_persists_is_refused_for_an_operator`,
    /// `operator_revoke_ends_a_notification_wait`.
    pub(crate) fn call_waiting<'a>(
        &'a self,
        mut inner: MutexGuard<'a, Inner<L>>,
        req: &Map<String, Value>,
        rec: Map<String, Value>,
        ctx: &Ctx,
        now: f64,
        started: Instant,
    ) -> Value {
        let wait = inner.notification_wait;
        let mut reply = inner.call(req, rec.clone(), ctx, now, started);
        let begun = Instant::now();
        let mut retry = 0_u64;
        let room = || {
            begun
                .elapsed()
                .checked_add(wait.poll)
                .is_some_and(|end| end <= wait.total)
        };
        while reply["code"] == json!(NOTIFICATION) && room() {
            drop(inner);
            std::thread::sleep(wait.poll);
            retry += 1;
            let now = self.now();
            inner = self.lock();
            inner.tick(now, ctx);
            let mut rec = rec.clone();
            rec.insert("notification_retry".into(), json!(retry));
            if inner.consent.locked_down {
                return inner.refuse(rec, "locked_out", "the operator locked the broker out");
            }
            reply = inner.call(req, rec, ctx, now, started);
        }
        if reply["code"] == json!(NOTIFICATION)
            && let Some(r) = reply.as_object_mut()
        {
            let waited = u64::try_from(begun.elapsed().as_millis()).unwrap_or(u64::MAX);
            r.insert("waited_ms".into(), json!(waited));
        }
        reply
    }
}
