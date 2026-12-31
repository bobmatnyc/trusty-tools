//! One paired extension worker on `service.sock` (`protocol.py` `Peer`).
//!
//! Why: broker-to-worker commands share one stream with the worker's replies,
//! matched by id; a lost reply must map to `OutcomeUnknown` for an op that may
//! have run and `BrowserDisconnected` for a read.
//! What: [`Peer::page`] draws the id, writes `{"id","op","email","grant",...}`,
//! waits 8 s and applies Python's reply rules; [`Peer::kill`] is
//! `writer.close()`, which also ends the browser read loop. A reply that
//! outlasts the wait no longer kills the connection (#12660): one busy tab
//! must not drop every session's link, so its id is [`Peer::expire`]d and the
//! late reply is dropped quietly. A reply for an id no command waits for is
//! dropped too; only [`WEDGED_AFTER`] timeouts in a row end the connection.
//! Test: `captured_exchanges_replay_byte_identically` (worker commands 0-2);
//! `a_read_the_worker_never_answers_keeps_the_lease_and_the_browser_link`;
//! `a_reply_no_command_waits_for_keeps_the_browser_link`.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::net::unix::OwnedWriteHalf;
use tokio::sync::{Notify, oneshot};

use crate::entropy::{Entropy, token_urlsafe};
use crate::pyjson::Json;
use crate::refusal::{
    MUTATING, PAGE_ERRORS, REFUSAL_FIELDS, Refusal, UNFINISHED, UNFINISHED_FIELDS, diagnostic_ok,
};
use crate::wire::write_frame;

// #12983: frames nobody waits for.
mod notes;
// `Peer.command`: the route-checked command behind the lease indicator (port phase 3).
mod command;

/// Seconds the broker waits for a worker reply (`PAGE_WAIT`).
pub const PAGE_WAIT: f64 = 8.0;

/// #12660: how many timed-out command ids a peer remembers, so their late replies are dropped.
const EXPIRED_KEEP: usize = 64;

/// #12660: reply timeouts in a row, with no reply between them, that end a
/// worker connection: a worker that holds the socket open but never answers.
pub const WEDGED_AFTER: u32 = 3;

/// Reply bookkeeping under one lock, so an id moves from `pending` to
/// `expired` in one step and a reply never finds it in neither (#12660).
#[derive(Default)]
struct Waits {
    /// Commands waiting for a reply, by id.
    pending: HashMap<String, oneshot::Sender<Json>>,
    /// Ids whose wait ran out, newest last; a late reply to one is dropped.
    expired: VecDeque<String>,
    /// Reply timeouts since the last reply the worker sent.
    timeouts: u32,
}

impl Waits {
    /// Drop a later reply to `ident` quietly; keeps the newest [`EXPIRED_KEEP`].
    fn remember(&mut self, ident: &str) {
        if self.expired.len() >= EXPIRED_KEEP {
            self.expired.pop_front();
        }
        self.expired.push_back(ident.to_owned());
    }
}

/// A connected, authenticated worker.
pub struct Peer {
    /// Profile id.
    pub profile: String,
    /// Case-folded email the worker must echo.
    pub email: String,
    /// Sealed browser key at handshake time.
    pub browser_key: String,
    /// Browser incarnation from `hello`.
    pub incarnation: String,
    /// This connection's generation uuid.
    pub generation: String,
    /// The pairing row at handshake time (`Peer.row`).
    pub route: crate::pairing::Route,
    writer: tokio::sync::Mutex<OwnedWriteHalf>,
    // #12660: pending, expired and the timeout run share one lock (`Waits`).
    waits: Mutex<Waits>,
    /// #12983: notes not yet written, oldest first (`notes.rs`).
    notes: Mutex<Vec<(i64, Json)>>,
    killed: Notify,
}

impl std::fmt::Debug for Peer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Peer")
            .field("profile", &self.profile)
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

fn lost(op: &str) -> Refusal {
    Refusal::new(if MUTATING.contains(&op) {
        "OutcomeUnknown"
    } else {
        "BrowserDisconnected"
    })
}

/// The refusal of page op `op` whose reply the broker stopped waiting for.
///
/// Why: the agent must learn the link stayed and, for a mutating op, that the
/// action may or may not have run (#12660).
/// What: `OutcomeUnknown` for a [`MUTATING`] op, else `BrowserDisconnected`,
/// with reason `reply_timeout`, site `broker.wait`, a `cause` and a `next` step.
/// Test: `a_reply_timeout_says_a_mutating_outcome_is_unknown`.
fn reply_timeout(op: &str) -> Refusal {
    let late = lost(op)
        .with("reason", crate::refusal::REPLY_TIMEOUT)
        .with("site", "broker.wait");
    crate::refusal::with_timeout_next(late)
}

impl Peer {
    /// A peer for a finished handshake.
    pub fn new(
        writer: OwnedWriteHalf,
        route: &crate::pairing::Route,
        incarnation: String,
        generation: String,
    ) -> Arc<Peer> {
        Arc::new(Peer {
            profile: route.profile.clone(),
            email: route.email.clone(),
            browser_key: route.browser_key.clone(),
            incarnation,
            generation,
            route: route.clone(),
            writer: tokio::sync::Mutex::new(writer),
            waits: Mutex::new(Waits::default()),
            notes: Mutex::new(Vec::new()),
            killed: Notify::new(),
        })
    }

    /// Close the connection: fail every pending command and stop the read loop.
    pub fn kill(&self) {
        self.waits().pending.clear();
        self.killed.notify_one();
    }

    /// Resolves once [`Peer::kill`] ran.
    pub async fn killed(&self) {
        self.killed.notified().await;
    }

    fn waits(&self) -> std::sync::MutexGuard<'_, Waits> {
        self.waits.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Wait for the reply to command `ident` on `tx`.
    fn await_reply(&self, ident: String, tx: oneshot::Sender<Json>) {
        self.waits().pending.insert(ident, tx);
    }

    /// Deliver a worker reply; `false` when no command waits or waited for that id.
    ///
    /// Why: a reply to an id this peer stopped waiting for is late, not foreign;
    /// ending the connection for it would drop every session's link (#12660).
    /// What: a known id gets the reply, dropped when its waiter is already gone;
    /// an [`Peer::expire`]d id is consumed with the reply dropped; both reset the
    /// timeout run. Any other id answers `false` and the caller drops it too.
    /// Test: `a_read_the_worker_never_answers_keeps_the_lease_and_the_browser_link`,
    /// `a_reply_racing_its_expiry_is_late_not_foreign`,
    /// `a_reply_between_timeouts_resets_the_wedged_count`.
    pub fn deliver(&self, id: &str, reply: Json) -> bool {
        let mut waits = self.waits();
        if let Some(sender) = waits.pending.remove(id) {
            waits.timeouts = 0;
            drop(waits);
            // #12660: a waiter that just timed out (or was dropped) makes this reply late, not foreign.
            let _ = sender.send(reply);
            return true;
        }
        let late = waits.expired.iter().position(|e| e == id);
        let late = late.and_then(|at| waits.expired.remove(at)).is_some();
        if late {
            // #12660: the worker answers, slowly; it is not wedged.
            waits.timeouts = 0;
        }
        late
    }

    /// Stop waiting for `ident` and remember it, so its late reply is dropped
    /// quietly; `true` when this ended the connection.
    ///
    /// Why: one busy tab must not drop every session's link, yet a worker that
    /// never answers must not stay connected forever (#12660).
    /// What: in one critical section moves a still-pending `ident` to expired
    /// (keeping the newest [`EXPIRED_KEEP`]) and counts the timeout; the
    /// [`WEDGED_AFTER`]th in a row calls [`Peer::kill`].
    /// Test: `a_third_timeout_in_a_row_ends_a_wedged_worker`,
    /// `a_reply_between_timeouts_resets_the_wedged_count`.
    fn expire(&self, ident: &str) -> bool {
        let wedged = {
            let mut waits = self.waits();
            // #12660: a reply delivered just as the wait ran out was no timeout.
            if waits.pending.remove(ident).is_none() {
                return false;
            }
            waits.remember(ident);
            waits.timeouts += 1;
            waits.timeouts >= WEDGED_AFTER
        };
        if wedged {
            self.kill();
        }
        wedged
    }

    /// One page command; returns the worker's `result` (or `null`).
    ///
    /// Why: the contract's reply rules in one place (`Peer.page`).
    /// What: a lost reply, or the worker's own `OutcomeUnknown` /
    /// `BrowserDisconnected`, is `OutcomeUnknown` for a mutating op else
    /// `BrowserDisconnected`, keeping (#12255) the worker's `UNFINISHED_FIELDS`
    /// tokens; (#12660) a wait that runs out keeps the connection and names
    /// reason `reply_timeout`, and a timeout names its `cause` and `next` step
    /// (`refusal::with_timeout_next`); (#12983) the user's Cancel is `OutcomeUnknown`
    /// for every op; an unknown error name is `BrowserRefused`; a
    /// known one keeps only `REFUSAL_FIELDS`, plus (#12777) the checked sizes of a
    /// `CaptureTooLarge` (`refusal::with_capture_sizes`) and (#11808) a well-formed
    /// `frame` on any worker refusal; a wrong email is `IdentityMismatch`, a
    /// wrong tab `TabMismatch`.
    /// Test: `captured_exchanges_replay_byte_identically`,
    /// `a_refused_frame_action_is_audited_with_the_frame_origin`,
    /// `an_unknown_click_outcome_names_its_site_and_where_it_landed`,
    /// `a_timed_out_click_names_its_cause_and_next_step`,
    /// `a_capture_too_large_refusal_tells_the_agent_the_size_and_the_limit`.
    pub async fn page(
        &self,
        entropy: &dyn Entropy,
        op: &str,
        grant: &str,
        args: Vec<(&str, Json)>,
    ) -> Result<Json, Refusal> {
        let ident = token_urlsafe(entropy, 18);
        let (tx, rx) = oneshot::channel();
        self.await_reply(ident.clone(), tx);
        let mut frame = Json::object([
            ("id", Json::from(ident.as_str())),
            ("op", Json::from(op)),
            ("email", Json::from(self.email.as_str())),
            ("grant", Json::from(grant)),
        ]);
        let want_tab = args
            .iter()
            .find(|(k, _)| *k == "tab")
            .map(|(_, v)| v.clone());
        // #13486: page_timing observes for its window before it answers.
        let wait = PAGE_WAIT + crate::pages_timing::extra_wait(op, &args);
        // #13580: page_capture_network captures for its window before it answers.
        let wait = wait + crate::pages_netcap::extra_wait(op, &args);
        // #11213: so does page_console_read.
        let wait = wait + crate::pages_console::extra_wait(op, &args);
        for (k, v) in args {
            frame.insert(k, v);
        }
        let sent = self.write(&frame).await;
        let observed = match sent {
            Ok(()) => tokio::time::timeout(Duration::from_secs_f64(wait), rx).await,
            Err(_) => {
                self.forget_id(&ident);
                self.kill();
                return Err(lost(op));
            }
        };
        let observed = match observed {
            Ok(Ok(reply)) => reply,
            // #12660: a busy page outlasted the wait; the worker is still connected, so the
            // connection, and every other session's link and lease on it, stays.
            Err(_elapsed) => {
                // #12660: the WEDGED_AFTER-th timeout in a row ended the link; say nothing of it staying.
                if self.expire(&ident) {
                    return Err(lost(op));
                }
                return Err(reply_timeout(op));
            }
            Ok(Err(_)) => {
                self.forget_id(&ident);
                self.kill();
                return Err(lost(op));
            }
        };
        self.forget_id(&ident);
        if observed.get("ok") != Some(&Json::Bool(true)) {
            let code = observed.get("error").and_then(Json::as_str);
            let Some(code) = code.filter(|c| PAGE_ERRORS.contains(c)) else {
                return Err(Refusal::new("BrowserRefused"));
            };
            // #11808: a well-formed `frame` (the child a frame action had resolved) is kept on any
            // refusal, an unfinished one included, so the audit names it; a malformed one is dropped.
            let frame = observed
                .get("frame")
                .filter(|f| crate::pages_frames::frame_ok(f))
                .cloned();
            let mut refusal = if UNFINISHED.contains(&code) {
                // #12255: an unfinished refusal keeps the worker's reason, site and landing point.
                let mut refusal = lost(op);
                for k in UNFINISHED_FIELDS {
                    if let Some(v) = observed.get(k).filter(|v| diagnostic_ok(v)) {
                        refusal = refusal.with(*k, v.clone());
                    }
                }
                // #12983: the user's Cancel is an unknown outcome for a read too.
                let refusal = crate::refusal::with_user_cancel(refusal, &observed);
                // #12660: a timeout names its cause and what to do next.
                crate::refusal::with_timeout_next(refusal)
            } else {
                let mut refusal = Refusal::new(code);
                for k in REFUSAL_FIELDS {
                    if let Some(v) = observed.get(k) {
                        refusal = refusal.with(*k, v.clone());
                    }
                }
                let refusal = crate::refusal::with_capture_sizes(refusal, &observed); // #12777
                // #12639: an extension older than the broker sends PermissionNeeded with no remedy,
                // and every worker sends InvalidUrl bare.
                let refusal =
                    crate::refusal::with_url_policy(crate::refusal::with_access_next(refusal));
                // #12440: NotPainted names its reason and next step; #14415: the step fits `op`.
                crate::pages_frames::with_paint_reason(op, refusal, &observed)
            };
            if let Some(frame) = frame {
                refusal = refusal.with("frame", frame);
            }
            return Err(refusal);
        }
        if observed.get("email").and_then(Json::as_str) != Some(self.email.as_str()) {
            return Err(Refusal::new("IdentityMismatch"));
        }
        if want_tab.is_some() && observed.get("tab") != want_tab.as_ref() {
            return Err(Refusal::new("TabMismatch"));
        }
        Ok(observed.get("result").cloned().unwrap_or(Json::Null))
    }

    fn forget_id(&self, ident: &str) {
        self.waits().pending.remove(ident);
    }

    /// Write a frame that is not a command (the hello acknowledgement).
    pub async fn send(&self, frame: &Json) -> Result<(), crate::wire::WireError> {
        self.write(frame).await
    }

    /// Write `frame`, after the notes that were left before it (#12983).
    async fn write(&self, frame: &Json) -> Result<(), crate::wire::WireError> {
        let mut w = self.writer.lock().await;
        self.write_notes(&mut w).await?;
        write_frame(&mut *w, frame).await
    }
}

#[cfg(test)]
mod tests;
