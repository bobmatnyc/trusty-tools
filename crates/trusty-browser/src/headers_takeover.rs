//! A tab with request headers changes its session (#14102).
//!
//! Why: headers outlive the lease they were set under, so the next session on
//! the tab would send them with its own page loads and clicks.
//! What: [`ActiveHeaders::take_over`] clears what another session set before
//! the caller acts on the tab. Sessions are told apart by `Owner::session`
//! (`Session.id`): the broker gives each `attach` a new one and never uses it
//! again, while two sessions of one agent share a grant. A set ended so
//! leaves a [`Cleared`] row, which [`ActiveHeaders::tell`] adds to the next reply of
//! the session that made the set, whatever that call was.
//! Test: `headers_tests.rs`; `tests/parity_pages/headers_takeover.rs`.

use std::time::Duration;

use trusty_secrets::SiteOrigin;

use super::{ActiveHeaders, Owner, Stage, Worker};
use crate::pyjson::Json;
use crate::refusal::Refusal;

/// Longest wait of a takeover for the commands before its own: a set that is
/// refused and its clear take two of the 8 s waits. Without a limit a queue of
/// them could outlast the agent's own wait (`mcp_session::TAKEOVER_TIMEOUT`).
pub(crate) const GATE_WAIT: Duration = Duration::from_secs(20);
/// The reply field that names the ended sets: `[{"tab", "origin"}]`, with
/// `"confirmed": false` when the clear was not confirmed.
const TOLD: &str = "headers_cleared";

/// A set that a takeover ended; holds no name and no value.
pub(super) struct Cleared {
    /// The session that made the set.
    pub(super) session: u64,
    tab: i64,
    origin: SiteOrigin,
    /// The worker confirmed the clear; otherwise its connection was dropped.
    confirmed: bool,
}

impl ActiveHeaders {
    /// Clear the headers another session than `session` set on the tab.
    ///
    /// Why: a set in flight, or a clear, may still be under way there, so it
    /// waits for the gate. What: without such headers it sends nothing and
    /// waits for nothing. An error is a clear that was not confirmed, which has
    /// dropped the connection, or no turn within [`GATE_WAIT`], which changed
    /// nothing. The caller must hold a claim on the tab, taken
    /// before the call, or another set could begin behind it.
    /// Test: `a_takeover_clears_only_another_sessions_headers`,
    /// `an_unconfirmed_takeover_is_refused_and_told_as_such`,
    /// `a_takeover_that_gets_no_turn_is_refused`,
    /// `a_takeover_waits_for_a_clear_under_way`.
    pub(crate) async fn take_over(
        &self,
        generation: &str,
        tab: i64,
        session: u64,
        worker: &impl Worker,
    ) -> Result<(), Refusal> {
        let foreign = || {
            let state = self.state();
            let mut owners = state.entries.iter().map(|e| &e.owner);
            let found =
                owners.find(|o| o.generation == generation && o.tab == tab && o.session != session);
            found.cloned()
        };
        if foreign().is_none() {
            return Ok(());
        }
        let wait = if cfg!(test) {
            Duration::from_millis(200)
        } else {
            GATE_WAIT
        };
        let Ok(_gate) = tokio::time::timeout(wait, self.gate.lock()).await else {
            return Err(Refusal::new("HeadersFailed"));
        };
        // Read again: what ended meanwhile is already cleared.
        let Some(owner) = foreign() else {
            return Ok(());
        };
        for entry in self.state().entries.iter_mut() {
            if entry.owner == owner && entry.stage == Stage::Live {
                entry.stage = Stage::Taken;
            }
        }
        self.send_clear(&owner, worker).await.map(drop)
    }

    /// The tab holds no rule: a clear was confirmed, or the tab is gone.
    ///
    /// Test: `a_closed_tab_or_lost_worker_drops_its_headers`.
    pub(super) fn tab_closed(&self, generation: &str, tab: i64) {
        self.leave(|o| o.generation == generation && o.tab == tab, true);
    }

    /// The worker's connection ended, so no clear can be sent.
    ///
    /// The extension removes every rule when its port closes. When the port
    /// closed because Chrome stopped the worker, that happens at the worker's
    /// next start, up to about a minute later.
    /// Call it after [`Worker::live`] became an error for the connection.
    /// Test: `a_closed_tab_or_lost_worker_drops_its_headers`,
    /// `an_unconfirmed_takeover_is_refused_and_told_as_such`.
    pub(crate) fn worker_gone(&self, generation: &str) {
        self.leave(|o| o.generation == generation, false);
    }

    /// Drop the entries `which` picks.
    ///
    /// What: when a takeover ended them, the session of each is owed a notice;
    /// a failed clear ends the connection, so that is every tab on it. One
    /// whose owner ended or failed already is owed none.
    /// Test: `an_ended_session_is_owed_no_notice`, `an_own_clear_leaves_no_notice`,
    /// `a_connection_lost_without_a_takeover_leaves_no_notice`.
    fn leave(&self, which: impl Fn(&Owner) -> bool, confirmed: bool) {
        let mut state = self.state();
        let all = std::mem::take(&mut state.entries);
        let (gone, kept): (Vec<_>, Vec<_>) = all.into_iter().partition(|e| which(&e.owner));
        state.entries = kept;
        if !gone.iter().any(|e| e.stage == Stage::Taken) {
            return;
        }
        let owed = gone.into_iter().filter(|e| e.stage != Stage::Ending);
        state.cleared.extend(owed.map(|e| Cleared {
            session: e.owner.session,
            tab: e.owner.tab,
            origin: e.origin,
            confirmed,
        }));
    }

    /// `reply`, with the notice of every set of `session` that a takeover ended.
    ///
    /// Why: that session would otherwise go on as if its headers were sent.
    /// What: each set is named once; a reply with no room for the notice goes
    /// out as it is and the next one carries it.
    /// Test: `a_takeover_clears_only_another_sessions_headers`,
    /// `a_notice_is_told_once`, `a_notice_is_told_to_its_own_session_only`,
    /// `a_notice_without_room_waits_for_the_next_reply`.
    pub(crate) fn tell(&self, session: u64, reply: Json) -> Json {
        let mut state = self.state();
        let all = std::mem::take(&mut state.cleared);
        let (mine, others): (Vec<_>, Vec<_>) = all.into_iter().partition(|c| c.session == session);
        state.cleared = others;
        if mine.is_empty() {
            return reply;
        }
        let row = |c: &Cleared| {
            let mut row = Json::object([
                ("tab", Json::Int(c.tab)),
                ("origin", Json::from(c.origin.as_str())),
            ]);
            if !c.confirmed {
                row.insert("confirmed", Json::Bool(false));
            }
            row
        };
        let mut told = reply.clone();
        told.insert(TOLD, Json::Array(mine.iter().map(row).collect()));
        if crate::frame::encode(&told).is_err() {
            state.cleared.extend(mine);
            return reply;
        }
        told
    }
}
