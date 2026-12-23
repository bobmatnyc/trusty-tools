//! A tab with request headers changes its session (#14102).
//!
//! Why: headers outlive the lease they were set under, so the next session on
//! the tab would send them with its own page loads and clicks.
//! What: [`ActiveHeaders::take_over`] clears what another session set before
//! the caller acts on the tab. Sessions are told apart by `Owner::session`
//! (`Session.id`): the broker gives each `attach` a new one and never uses it
//! again, while two sessions of one agent share a grant. A cleared set leaves
//! a [`Cleared`] row, which [`ActiveHeaders::tell`] adds to the next reply of
//! the session that made the set, whatever that call was.
//! Test: `headers_tests.rs`; `tests/parity_pages/headers_takeover.rs`.

use super::{ActiveHeaders, Origin, Stage, Worker};
use crate::pyjson::Json;
use crate::refusal::Refusal;

/// The reply field that names cleared sets: `[{"tab", "origin"}]`.
const TOLD: &str = "headers_cleared";

/// A set that a takeover cleared; holds no name and no value.
pub(super) struct Cleared {
    /// The session that made the set.
    pub(super) session: u64,
    tab: i64,
    origin: Origin,
}

impl ActiveHeaders {
    /// Clear the headers another session than `session` set on the tab.
    ///
    /// Why: a set in flight, or a clear, may still be under way there, so it
    /// waits for the gate. What: without such headers it sends nothing and
    /// waits for nothing. An error is a clear that was not confirmed; it has
    /// dropped the connection. The caller must hold a claim on the tab, taken
    /// before the call, or another set could begin behind it.
    /// Test: `a_takeover_clears_only_another_sessions_headers`,
    /// `an_unconfirmed_takeover_is_refused_and_told_to_nobody`,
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
        let _gate = self.gate.lock().await;
        // Read again: what ended meanwhile is already cleared.
        let Some(owner) = foreign() else {
            return Ok(());
        };
        // Not marked as ending, so `tab_closed` sees that its owner still stands.
        self.send_clear(&owner, worker).await
    }

    /// The tab holds no rule: a clear was confirmed, or the tab is gone.
    ///
    /// What: drops the tab's entries. One still in force was cleared for
    /// another session, so its own session is owed a notice; an entry that was
    /// ending is owed none. Test: `a_closed_tab_or_lost_worker_drops_its_headers`,
    /// `an_ended_session_is_owed_no_notice`.
    pub(super) fn tab_closed(&self, generation: &str, tab: i64) {
        let mut state = self.state();
        let entries = std::mem::take(&mut state.entries);
        for entry in entries {
            if entry.owner.generation != generation || entry.owner.tab != tab {
                state.entries.push(entry);
            } else if entry.stage == Stage::Live {
                state.cleared.push(Cleared {
                    session: entry.owner.session,
                    tab,
                    origin: entry.origin,
                });
            }
        }
    }

    /// `reply`, with the notice of every set a takeover cleared for `session`.
    ///
    /// Why: that session would otherwise go on as if its headers were sent.
    /// What: each set is named once; a reply with no room for the notice goes
    /// out as it is and the next one carries it.
    /// Test: `a_takeover_clears_only_another_sessions_headers`,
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
            Json::object([
                ("tab", Json::Int(c.tab)),
                ("origin", Json::from(c.origin.as_str())),
            ])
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
