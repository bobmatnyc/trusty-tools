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
//! late reply is dropped quietly.
//! Test: `captured_exchanges_replay_byte_identically` (worker commands 0-2);
//! `a_read_the_worker_never_answers_keeps_the_lease_and_the_browser_link`.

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

// `Peer.command`: the route-checked command behind the lease indicator (port phase 3).
mod command;

/// Seconds the broker waits for a worker reply (`PAGE_WAIT`).
pub const PAGE_WAIT: f64 = 8.0;

/// #12660: how many timed-out command ids a peer remembers, so their late replies are dropped.
const EXPIRED_KEEP: usize = 64;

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
    pending: Mutex<HashMap<String, oneshot::Sender<Json>>>,
    /// #12660: ids whose wait ran out, newest last; a late reply to one is not `UnexpectedReply`.
    expired: Mutex<VecDeque<String>>,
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
            pending: Mutex::new(HashMap::new()),
            expired: Mutex::new(VecDeque::new()),
            killed: Notify::new(),
        })
    }

    /// Close the connection: fail every pending command and stop the read loop.
    pub fn kill(&self) {
        self.pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        self.killed.notify_one();
    }

    /// Resolves once [`Peer::kill`] ran.
    pub async fn killed(&self) {
        self.killed.notified().await;
    }

    /// Deliver a worker reply; `false` when no command waits for that id.
    ///
    /// Why: a reply to an id this peer stopped waiting for is late, not foreign;
    /// ending the connection for it would drop every session's link (#12660).
    /// What: a known id gets the reply, dropped when its waiter is already gone;
    /// an [`Peer::expire`]d id is consumed and answers `true` with the reply
    /// dropped; any other id answers `false`.
    /// Test: `a_read_the_worker_never_answers_keeps_the_lease_and_the_browser_link`.
    pub fn deliver(&self, id: &str, reply: Json) -> bool {
        let sender = self
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(id);
        if let Some(sender) = sender {
            // #12660: a waiter that just timed out (or was dropped) makes this reply late, not foreign.
            let _ = sender.send(reply);
            return true;
        }
        let mut expired = self.expired.lock().unwrap_or_else(PoisonError::into_inner);
        let late = expired.iter().position(|e| e == id);
        late.and_then(|at| expired.remove(at)).is_some()
    }

    /// #12660: stop waiting for `ident` and remember it, so its late reply is dropped quietly.
    fn expire(&self, ident: &str) {
        self.forget_id(ident);
        let mut expired = self.expired.lock().unwrap_or_else(PoisonError::into_inner);
        if expired.len() >= EXPIRED_KEEP {
            expired.pop_front();
        }
        expired.push_back(ident.to_owned());
    }

    /// One page command; returns the worker's `result` (or `null`).
    ///
    /// Why: the contract's reply rules in one place (`Peer.page`).
    /// What: a lost reply, or the worker's own `OutcomeUnknown` /
    /// `BrowserDisconnected`, is `OutcomeUnknown` for a mutating op else
    /// `BrowserDisconnected`, keeping (#12255) the worker's `UNFINISHED_FIELDS`
    /// tokens; (#12660) a wait that runs out keeps the connection and names
    /// reason `reply_timeout`, and a timeout names its `cause` and `next` step
    /// (`refusal::with_timeout_next`); an unknown error name is `BrowserRefused`; a
    /// known one keeps only `REFUSAL_FIELDS`, plus (#11808) a well-formed
    /// `frame` on any worker refusal; a wrong email is `IdentityMismatch`, a
    /// wrong tab `TabMismatch`.
    /// Test: `captured_exchanges_replay_byte_identically`,
    /// `a_refused_frame_action_is_audited_with_the_frame_origin`,
    /// `an_unknown_click_outcome_names_its_site_and_where_it_landed`,
    /// `a_timed_out_click_names_its_cause_and_next_step`.
    pub async fn page(
        &self,
        entropy: &dyn Entropy,
        op: &str,
        grant: &str,
        args: Vec<(&str, Json)>,
    ) -> Result<Json, Refusal> {
        let ident = token_urlsafe(entropy, 18);
        let (tx, rx) = oneshot::channel();
        self.pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(ident.clone(), tx);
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
        for (k, v) in args {
            frame.insert(k, v);
        }
        let sent = {
            let mut w = self.writer.lock().await;
            write_frame(&mut *w, &frame).await
        };
        let observed = match sent {
            Ok(()) => tokio::time::timeout(Duration::from_secs_f64(PAGE_WAIT), rx).await,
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
                self.expire(&ident);
                let late = lost(op)
                    .with("reason", crate::refusal::REPLY_TIMEOUT)
                    .with("site", "broker.wait");
                return Err(crate::refusal::with_timeout_next(late));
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
                // #12660: a timeout names its cause and what to do next.
                crate::refusal::with_timeout_next(refusal)
            } else {
                let mut refusal = Refusal::new(code);
                for k in REFUSAL_FIELDS {
                    if let Some(v) = observed.get(k) {
                        refusal = refusal.with(*k, v.clone());
                    }
                }
                // #12639: an extension older than the broker sends PermissionNeeded with no remedy.
                crate::refusal::with_access_next(refusal)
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
        self.pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(ident);
    }

    /// Write a frame that is not a command (the hello acknowledgement).
    pub async fn send(&self, frame: &Json) -> Result<(), crate::wire::WireError> {
        let mut w = self.writer.lock().await;
        write_frame(&mut *w, frame).await
    }
}
