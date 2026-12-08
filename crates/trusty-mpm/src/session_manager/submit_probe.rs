//! Post-send submit observation for `session_send` / `tm session send` (#5699).
//!
//! Why: [`SessionManager::send_input`](super::manager::SessionManager::send_input)
//! reports success as soon as the two tmux subprocesses exit 0, and the
//! `session_send` MCP tool turned that into `{"sent": true}`. Characters
//! reaching the pane is NOT the same fact as the message being submitted: a
//! long single-line send crosses Claude Code's bracketed-paste threshold, the
//! harness collapses it into a `[Pasted text #1]` placeholder, and the trailing
//! Enter is consumed as paste content instead of committing the buffer. The
//! text then sits in the input buffer indefinitely while the caller believes it
//! was delivered — the tool reported success on the exact failure it exists to
//! catch. Observed twice on live sessions (issue #5699, 2026-08 and 2026-09-16).
//! What: a pure classifier over captured pane text
//! ([`classify_submit`]) plus the manager wrapper
//! [`SessionManager::send_input_observed`] that sends, re-reads the pane, and
//! returns the [`SubmitState`] it can actually observe. The classification is
//! deliberately three-valued — a pane that could not be read reports
//! [`SubmitState::Unverified`] rather than claiming either outcome, so the
//! caller is never told "submitted" on no evidence.
//! Test: `classify_submit_*` in this module's `tests`;
//! `send_input_observed_reports_unsubmitted_paste` and
//! `send_input_observed_reports_submitted_on_a_clean_prompt` in
//! `send_input_gate_tests.rs`; `session_send_reports_an_unsubmitted_paste` in
//! `daemon::mcp_session`.

use super::box_residual::{BoxResidual, box_residual};
use super::manager::{ManagedError, ManagedTmuxDriver, SessionManager};
use super::record::ManagedSessionId;
use super::relay_gate::{RelayVerdict, SendOrigin, relay_verdict};
use crate::core::sm::control::Submit;

/// Number of trailing pane lines the submit probe inspects.
///
/// Why: a collapsed-paste placeholder renders on the prompt line at the bottom
/// of the pane. A short tail is enough to see it and keeps the extra capture
/// cheap, matching `task_inject`'s `MODAL_PROBE_LINES` reasoning.
const SUBMIT_PROBE_LINES: usize = 20;

/// Pane copy that means the injected text is sitting UNSUBMITTED in Claude
/// Code's input buffer as a collapsed bracketed paste (#5699).
///
/// Why: the harness does not echo long pasted input verbatim — it renders a
/// placeholder on the prompt line and waits for an explicit submit. Both
/// recorded incidents showed one of these two shapes: the numbered placeholder
/// (`❯ [Pasted text #1][Pasted text #2]`) and the collapsed-paste hint. Seeing
/// either AFTER a send is direct evidence the Enter did not commit.
const UNSUBMITTED_PASTE_MARKERS: &[&str] = &["[Pasted text #", "paste again to expand"];

/// Interval between input-box reads while waiting for the typed text to echo.
const ECHO_POLL: std::time::Duration = std::time::Duration::from_millis(100);

/// Longest wait for the typed text to echo before the send is abandoned.
///
/// Why (#10747): a busy pane can take a moment to render a paste; a short
/// message that echoes at once costs one [`ECHO_POLL`] of added latency.
const ECHO_DEADLINE: std::time::Duration = std::time::Duration::from_secs(2);

/// Rows the echo check reads; the input box sits at the bottom of the pane.
const ECHO_PROBE_LINES: usize = 40;

/// Interval between box reads while clearing an unechoed send (#12236).
pub(super) const CLEAR_POLL: std::time::Duration = std::time::Duration::from_millis(100);

/// Longest wait for the box to read empty after an unechoed send (#12236).
///
/// Why: a paste that renders late lands after the first `C-u`; one second
/// covers a busy pane's render and bounds the send when the box never clears.
pub(super) const CLEAR_DEADLINE: std::time::Duration = std::time::Duration::from_secs(1);

/// Interval between post-Enter reads while a paste still shows (#11798).
const SUBMIT_POLL: std::time::Duration = std::time::Duration::from_millis(250);

/// Longest wait for the receiver to commit a paste after Enter (#11798).
///
/// Why: the #11798 receiver committed its queued paste about 1 s after the
/// Enter; three seconds covers that with margin and costs nothing on a send
/// that commits at once.
const SUBMIT_DEADLINE: std::time::Duration = std::time::Duration::from_secs(3);

/// Pane copy meaning the receiver is mid-turn, so it may still commit a
/// queued paste (#11798). Mirrors `trusty_architect`'s `is_active` and
/// `has_waiting` status matchers.
pub(super) const BUSY_MARKERS: &[&str] = &["esc to interrupt", "background agent"];

/// What a post-send pane read could establish about the message's submission.
///
/// Why: the pre-#5699 `sent: true` boolean conflated three distinct facts —
/// "committed", "still in the input buffer", and "could not tell". Only the
/// middle one is a failure, and only the first one is a success; collapsing the
/// third into either is what made the tool fail open.
/// What: a three-valued verdict, serialized on the wire as [`Self::as_str`].
/// Test: `classify_submit_*` in this module's `tests`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmitState {
    /// The pane showed no pending paste buffer after the send.
    Submitted,
    /// The pane still shows a collapsed bracketed paste — the text was typed
    /// but never committed.
    UnsubmittedPaste,
    /// The pane could not be read, or (#11798) a busy receiver still showed
    /// the paste when the re-read window closed; neither outcome was
    /// established, so the sender must not resend.
    Unverified,
    /// #10747: the input box never showed the typed text (or a paste
    /// placeholder for it), so Enter was NOT pressed; #12236: a read after
    /// the clear showed the box empty.
    NotEchoed,
    /// #12236: as [`Self::NotEchoed`], but no read after the clear showed
    /// the box empty, so the text may still sit in it.
    NotEchoedUncleared,
    /// #10747: the input box already held text (a user draft or a stale
    /// paste placeholder) or could not be read, so nothing was typed.
    InputNotEmpty,
    /// #12897: a relay into a PM session named no `Task: <id>` under
    /// `[pm] task_ref_mode = "refuse"`; nothing was typed.
    TaskIdMissing,
}

impl SubmitState {
    /// Wire spelling, used by the MCP `session_send` response's `submit_state`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Submitted => "submitted",
            Self::UnsubmittedPaste => "unsubmitted_paste",
            Self::Unverified => "unverified",
            Self::NotEchoed => "not_echoed",
            Self::NotEchoedUncleared => "not_echoed_uncleared",
            Self::InputNotEmpty => "input_not_empty",
            Self::TaskIdMissing => "task_id_missing",
        }
    }

    /// Why the message was not delivered, or (#11798) why delivery is
    /// unconfirmed; `None` only for `Submitted`.
    pub fn reason(self) -> Option<&'static str> {
        match self {
            Self::UnsubmittedPaste => Some("the text sits unsubmitted as a collapsed paste"),
            Self::NotEchoed => Some(
                "the input box did not show the full text before Enter; nothing was \
                 submitted and the box was cleared",
            ),
            // #12236: never claim a clear no read confirmed.
            Self::NotEchoedUncleared => Some(
                "not_echoed_uncleared: the input box did not show the full text before \
                 Enter, so nothing was submitted, but no read after clearing showed the \
                 box empty; it may still hold the text - read the pane before sending again",
            ),
            Self::InputNotEmpty => Some(
                "input_not_empty: the input box was not provably empty before typing; \
                 nothing was typed",
            ),
            Self::TaskIdMissing => Some(crate::core::task_ref::RELAY_REFUSED_REASON),
            // #11798: the sender must not resend; a resend delivers twice.
            Self::Unverified => Some(
                "unverified: submission could not be confirmed and the receiver may \
                 still commit it; do not resend - read the pane first",
            ),
            Self::Submitted => None,
        }
    }

    /// Whether the message may be treated as delivered.
    ///
    /// Why: `false` ONLY for the positively-observed failure. An unreadable
    /// pane keeps the pre-#5699 answer (`true`) rather than inventing a
    /// failure — every hermetic caller and every driver without a capture
    /// would otherwise start reporting a delivery problem that was never
    /// observed. The `submit_state` field carries the distinction the boolean
    /// cannot.
    /// Test: `classify_submit_unreadable_pane_is_unverified`.
    pub fn delivered(self) -> bool {
        !matches!(
            self,
            Self::UnsubmittedPaste
                | Self::NotEchoed
                | Self::NotEchoedUncleared
                | Self::InputNotEmpty
                | Self::TaskIdMissing
        )
    }
}

/// A send's [`SubmitState`] plus, for a failed clear, what the box still held.
///
/// Why: #12236: `not_echoed_uncleared` alone left the caller to read the pane
/// to learn what was stranded in the box.
/// What: `residual` is `Some` only for [`SubmitState::NotEchoedUncleared`].
/// Test: `send_input_observed_reports_a_truncated_prefix_left_in_the_box`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmitOutcome {
    /// The verdict, as [`SessionManager::send_input_observed`] returns it.
    pub state: SubmitState,
    /// What the last read after the failed clear saw in the box.
    pub residual: Option<BoxResidual>,
    /// #12897: set when a relay with no `Task: <id>` was let through in warn
    /// mode; the HTTP and MCP answers carry it as `warning`.
    pub warning: Option<&'static str>,
}

impl From<SubmitState> for SubmitOutcome {
    fn from(state: SubmitState) -> Self {
        Self {
            state,
            residual: None,
            warning: None,
        }
    }
}

/// Pure classifier: what does this post-send pane capture prove? (#5699)
///
/// Why: split from the manager wrapper so the marker match is unit-testable
/// with no tmux driver, mirroring `task_inject::pane_shows_blocking_modal`.
/// What: an empty/whitespace capture is [`SubmitState::Unverified`] (the
/// capture failed, or the driver has none); a capture containing any
/// [`UNSUBMITTED_PASTE_MARKERS`] entry is
/// [`SubmitState::UnsubmittedPaste`]; anything else is
/// [`SubmitState::Submitted`].
/// Test: `classify_submit_flags_a_collapsed_paste`,
/// `classify_submit_flags_the_expand_hint`,
/// `classify_submit_clean_prompt_is_submitted`,
/// `classify_submit_unreadable_pane_is_unverified`.
pub fn classify_submit(pane_text: &str) -> SubmitState {
    if pane_text.trim().is_empty() {
        return SubmitState::Unverified;
    }
    if UNSUBMITTED_PASTE_MARKERS
        .iter()
        .any(|m| pane_text.contains(m))
    {
        return SubmitState::UnsubmittedPaste;
    }
    SubmitState::Submitted
}

impl SessionManager {
    /// Send a line into a session's pane and report the submit state that a
    /// pane read can actually establish (#5699).
    ///
    /// Why: the MCP `session_send` tool's caller is a PM coordinating another
    /// live session — it acts on the answer, so an answer that cannot fail is
    /// worse than no answer. This is the observing wrapper; plain
    /// [`Self::send_input`] is left untouched for the callers (task injection,
    /// the HTTP route, the proxy backend) whose contract is `Result<(), _>`.
    /// What: runs [`Self::send_input`]'s readiness/modal refusals, then types
    /// `text` WITHOUT Enter through the same owned-pane gate. #10747: only for
    /// a Claude Code runtime (other runtimes have no `❯` box and keep the
    /// type-plus-Enter send): it first reads the box with escapes and answers
    /// [`SubmitState::InputNotEmpty`], typing nothing, unless
    /// [`trusty_architect::input_state_for_send`] accepts input. It then polls
    /// the input box every [`ECHO_POLL`] for up to [`ECHO_DEADLINE`] until
    /// [`trusty_architect::box_holds_text`] holds; only then is Enter pressed.
    /// No echo by the deadline: [`clear_unechoed_box`] clears the box and the
    /// answer is [`SubmitState::NotEchoed`], or (#12236)
    /// [`SubmitState::NotEchoedUncleared`] when no read shows it empty. After
    /// Enter it re-captures the tail of the pane that gate proved (#9101: never a fresh, ungated lookup) and runs
    /// [`classify_submit`] over it, re-reading while a paste lingers (#11798,
    /// [`Self::probe_after_enter`]). A send that was REFUSED never reaches the
    /// probe — the `Err` already says nothing was typed. A capture error
    /// yields an empty string, which [`classify_submit`] reads as
    /// [`SubmitState::Unverified`].
    /// Test: `send_input_observed_reports_unsubmitted_paste`,
    /// `send_input_observed_reports_submitted_on_a_clean_prompt`,
    /// `send_input_observed_withholds_enter_when_the_head_is_dropped`,
    /// `send_input_observed_presses_enter_after_a_full_echo` in
    /// `send_input_gate_tests.rs`.
    pub async fn send_input_observed(
        &self,
        id: &ManagedSessionId,
        text: &str,
        origin: SendOrigin,
    ) -> Result<SubmitState, ManagedError> {
        Ok(self
            .send_input_observed_outcome(id, text, origin)
            .await?
            .state)
    }

    /// [`Self::send_input_observed`], with the box text a failed clear left.
    ///
    /// Why: #12236: the `session_send` answer reports the stranded text so
    /// the caller need not read the pane to learn it.
    /// What: the same send; a [`SubmitState::NotEchoedUncleared`] verdict
    /// carries the [`BoxResidual`] of the last read after the clear.
    /// Test: `send_input_observed_reports_a_paste_that_lands_after_the_clear_deadline`,
    /// `send_input_observed_reports_a_truncated_prefix_left_in_the_box`,
    /// `send_input_observed_reports_unknown_text_when_the_box_read_fails`,
    /// `send_input_observed_never_presses_enter_on_a_busy_unechoed_pane`.
    /// #12897: `origin` is mandatory; a [`SendOrigin::Relay`] into a Claude
    /// Code record with no ledger `Task: <id>` is refused before any pane read
    /// ([`SubmitState::TaskIdMissing`]) or let through with `warning` set, per
    /// its mode ([`super::relay_gate::relay_verdict`]). Test:
    /// `relay_refuse_mode_types_nothing`, `relay_warn_mode_delivers_with_a_warning`.
    pub async fn send_input_observed_outcome(
        &self,
        id: &ManagedSessionId,
        text: &str,
        origin: SendOrigin,
    ) -> Result<SubmitOutcome, ManagedError> {
        // #12897: the gate runs before any pane read or keystroke. A failed
        // lookup is left to the send below, which answers it as before.
        let verdict = match self.get(id).await {
            Ok(record) => relay_verdict(origin, record.runtime, text),
            Err(_) => RelayVerdict::Pass,
        };
        if verdict == RelayVerdict::Refuse {
            tracing::warn!(session = %id, "session send: relay refused, no Task: <id> reference (#12897)");
            return Ok(SubmitState::TaskIdMissing.into());
        }
        let mut outcome = self.send_observed_unchecked(id, text).await?;
        if verdict == RelayVerdict::Warn {
            tracing::warn!(session = %id, "session send: relay delivered with no Task: <id> reference (#12897)");
            outcome.warning = Some(crate::core::task_ref::RELAY_WARNING);
        }
        Ok(outcome)
    }

    /// The observed send with no task-id gate; only
    /// [`Self::send_input_observed_outcome`] calls it.
    async fn send_observed_unchecked(
        &self,
        id: &ManagedSessionId,
        text: &str,
    ) -> Result<SubmitOutcome, ManagedError> {
        self.check_send_input_ready(id).await?;
        let record = self.get(id).await?;
        // #10747: the echo check reads Claude Code's `❯` box; other runtimes
        // have none, so they keep the type-plus-Enter send.
        if record.runtime != crate::runtime::RuntimeKind::ClaudeCode {
            let (name, pane) = self.inject_into_owned(id, text, Submit::Enter).await?;
            return Ok(self.probe_after_enter(&name, &pane).await.into());
        }
        let (record, pane) = self.live_owned_pane(id, record).await?;
        let tmux = super::tmux_route::route(self.tmux.as_ref(), &record)?;
        // #10747: never type into a box holding a draft or a stale paste
        // placeholder; the echo check would pass on it and C-u would erase it.
        let before = tmux
            .capture_pane_escaped(&record.tmux_name, &pane, ECHO_PROBE_LINES)
            .unwrap_or_default();
        if !trusty_architect::input_state_for_send(&before).accepts_input() {
            tracing::warn!(session = %id, "session_send: input box not empty; not typed (#10747)");
            return Ok(SubmitState::InputNotEmpty.into());
        }
        // #10747: type without Enter; Enter waits for the echo check below.
        let (name, pane) = self.inject_into_owned(id, text, Submit::NoSubmit).await?;
        let key = |k: &str| tmux.send_key_to_pane(&name, &pane, k);
        let deadline = tokio::time::Instant::now() + ECHO_DEADLINE;
        loop {
            tokio::time::sleep(ECHO_POLL).await;
            let cap = tmux
                .capture_pane(&name, &pane, ECHO_PROBE_LINES)
                .unwrap_or_default();
            if trusty_architect::box_holds_text(&cap, text) {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                // #12646: name what the last read saw, once per miss.
                let cause = echo_miss_cause(&cap);
                // #10747: an unverified box is never submitted; clear it.
                // #12236: and report the clear only once a read confirms it.
                let Some(residual) = clear_unechoed_box(&*tmux, &name, &pane).await? else {
                    tracing::warn!(session = %id, %cause, "session_send: text did not echo; not submitted (#10747)");
                    return Ok(SubmitState::NotEchoed.into());
                };
                tracing::warn!(session = %id, %cause, "session_send: text did not echo and the box did not clear (#12236)");
                // #12236: report what the last read saw in the box.
                return Ok(SubmitOutcome {
                    state: SubmitState::NotEchoedUncleared,
                    residual: Some(residual),
                    warning: None,
                });
            }
        }
        key("Enter")?;
        Ok(self.probe_after_enter(&name, &pane).await.into())
    }

    /// The #5699 read after Enter, re-read while a paste lingers (#11798).
    ///
    /// Why: a busy receiver commits a queued paste about a second after the
    /// Enter. One read taken before that reported `unsubmitted_paste`, and
    /// the sender resent a message that was then delivered twice.
    /// What: runs [`classify_submit`] over the pane's tail; while it reads
    /// [`SubmitState::UnsubmittedPaste`], re-reads every [`SUBMIT_POLL`] for
    /// up to [`SUBMIT_DEADLINE`]. The first `Submitted` read wins. A paste
    /// still showing at the deadline goes through [`settle_paste`].
    /// Test: `send_input_observed_waits_for_a_busy_receiver_to_commit_the_paste`,
    /// `send_input_observed_is_unverified_when_a_busy_receiver_keeps_the_paste`
    /// in `send_input_gate_tests.rs`.
    async fn probe_after_enter(&self, name: &str, pane: &str) -> SubmitState {
        let deadline = tokio::time::Instant::now() + SUBMIT_DEADLINE;
        loop {
            let tail = self
                .tmux
                .capture_pane(name, pane, SUBMIT_PROBE_LINES)
                .unwrap_or_default();
            let state = classify_submit(&tail);
            // #11798: only a lingering paste is worth another read.
            if state != SubmitState::UnsubmittedPaste {
                return state;
            }
            if tokio::time::Instant::now() >= deadline {
                return settle_paste(&tail);
            }
            tokio::time::sleep(SUBMIT_POLL).await;
        }
    }
}

/// Clears the box after a send that did not echo; `None` once a read shows
/// it empty, else what the last read saw (#12236).
///
/// Why: one unchecked `C-u` left the text in the box while the answer said
/// it was cleared, and a later Enter in that session would submit it
/// (#12236). A paste that renders after the key survives a single clear.
/// What: presses `C-u`, waits [`CLEAR_POLL`], and reads the box with
/// escapes; [`trusty_architect::input_state_for_send`] accepting input
/// answers `None`. Otherwise it clears and reads again until
/// [`CLEAR_DEADLINE`], then reads once more without a key and answers that
/// read's [`box_residual`] (`None` if it shows the box empty). A failed read
/// is never an empty box: it answers [`BoxResidual::Unknown`].
/// A failed key press is `Err`.
/// Test: `send_input_observed_reports_a_box_the_clear_did_not_empty`,
/// `send_input_observed_reports_an_unreadable_box_after_the_clear`,
/// `send_input_observed_clears_again_when_the_first_clear_misses`,
/// `send_input_observed_reports_a_paste_that_lands_after_the_clear_deadline`,
/// `send_input_observed_reports_a_truncated_prefix_left_in_the_box`,
/// `send_input_observed_reports_unknown_text_when_the_box_read_fails` in
/// `send_input_gate_tests.rs`.
async fn clear_unechoed_box(
    tmux: &dyn ManagedTmuxDriver,
    name: &str,
    pane: &str,
) -> Result<Option<BoxResidual>, ManagedError> {
    let deadline = tokio::time::Instant::now() + CLEAR_DEADLINE;
    // #12236: a failed read never counts as an empty box.
    let read = async || {
        tokio::time::sleep(CLEAR_POLL).await;
        let cap = tmux.capture_pane_escaped(name, pane, ECHO_PROBE_LINES);
        let empty = cap
            .as_ref()
            .is_ok_and(|c| trusty_architect::input_state_for_send(c).accepts_input());
        (empty, cap)
    };
    loop {
        tmux.send_key_to_pane(name, pane, "C-u")?;
        if read().await.0 {
            return Ok(None);
        }
        if tokio::time::Instant::now() >= deadline {
            break;
        }
    }
    // #12236: one read after the deadline, no key, so a paste that lands
    // after the last clear is reported; unknown when that read failed.
    let (empty, cap) = read().await;
    if empty {
        return Ok(None);
    }
    Ok(Some(cap.map_or(BoxResidual::Unknown, |c| box_residual(&c))))
}

/// The verdict for a paste still showing when [`SUBMIT_DEADLINE`] passes (#11798).
///
/// Why: a receiver mid-turn may still commit the paste after the window, so
/// its lingering paste proves nothing; an idle receiver's does (#5699).
/// What: [`SubmitState::Unverified`] when the tail shows a running turn (any
/// [`BUSY_MARKERS`] entry), else [`SubmitState::UnsubmittedPaste`].
/// Test: `settle_paste_*` in this module's `tests`.
fn settle_paste(tail: &str) -> SubmitState {
    if BUSY_MARKERS.iter().any(|m| tail.contains(m)) {
        SubmitState::Unverified
    } else {
        SubmitState::UnsubmittedPaste
    }
}

/// What the last echo read saw when the text did not echo (#12646).
///
/// Why: the not-echoed log line named no cause, so three lost sends on
/// 2026-12-04 could not be told apart from the daemon log.
/// What: an empty capture is a failed read; no `❯` row is no input box; an
/// empty box is text that never landed; otherwise the box's `❯` row, cut to
/// [`ECHO_CAUSE_CHARS`] characters, so a dropped head or a new wrap shape
/// shows in the log.
/// Test: `echo_miss_cause_names_each_shape` in this module's `tests`.
fn echo_miss_cause(cap: &str) -> String {
    use trusty_architect::InputState;
    if cap.trim().is_empty() {
        return "pane read failed or empty".to_owned();
    }
    match trusty_architect::classify_input(cap) {
        (InputState::NoPrompt, _) => "no input box on screen".to_owned(),
        (InputState::Empty | InputState::Suggestion, _) => "input box stayed empty".to_owned(),
        (_, row) => {
            let head: String = row.chars().take(ECHO_CAUSE_CHARS).collect();
            format!("input box row does not start with the text: {head:?}")
        }
    }
}

/// Characters of the box row the #12646 cause line quotes.
const ECHO_CAUSE_CHARS: usize = 60;

#[cfg(test)]
mod tests {
    use super::*;

    /// #12646: each not-echoed shape gets its own cause.
    /// Test: itself.
    #[test]
    fn echo_miss_cause_names_each_shape() {
        assert_eq!(echo_miss_cause("  \n"), "pane read failed or empty");
        assert_eq!(echo_miss_cause("● Working…\n"), "no input box on screen");
        assert_eq!(echo_miss_cause("out\n❯ \n"), "input box stayed empty");
        let cause = echo_miss_cause("out\n❯ to avoid chasing the guard\n");
        assert!(cause.contains("\"to avoid chasing the guard\""), "{cause}");
    }

    /// The exact prompt line issue #5699 recorded on the live session.
    /// Test: itself.
    #[test]
    fn classify_submit_flags_a_collapsed_paste() {
        let pane = "❯ [Pasted text #1][Pasted text #2]";
        assert_eq!(classify_submit(pane), SubmitState::UnsubmittedPaste);
        assert!(!classify_submit(pane).delivered());
    }

    /// The 2026-09-16 recurrence's shape — the collapsed-paste hint rather
    /// than the numbered placeholder.
    /// Test: itself.
    #[test]
    fn classify_submit_flags_the_expand_hint() {
        assert_eq!(
            classify_submit("ctrl+r to paste again to expand"),
            SubmitState::UnsubmittedPaste
        );
    }

    /// A pane back at its ready prompt proves the buffer committed.
    /// Test: itself.
    #[test]
    fn classify_submit_clean_prompt_is_submitted() {
        let state = classify_submit("● Running the tests…\n❯ ");
        assert_eq!(state, SubmitState::Submitted);
        assert!(state.delivered());
    }

    /// An unreadable pane must claim NEITHER outcome — and must not start
    /// reporting a delivery failure it never observed.
    /// Test: itself.
    #[test]
    fn classify_submit_unreadable_pane_is_unverified() {
        let state = classify_submit("   \n  ");
        assert_eq!(state, SubmitState::Unverified);
        assert!(state.delivered());
        assert_eq!(state.as_str(), "unverified");
        // #11798: the reason tells the sender not to resend.
        assert!(state.reason().is_some_and(|r| r.contains("do not resend")));
    }

    /// #11798: a paste on a receiver mid-turn may still be committed.
    /// Test: itself.
    #[test]
    fn settle_paste_on_a_busy_receiver_is_unverified() {
        let tail = "✻ Waiting for 1 background agent (esc to interrupt)\n❯ [Pasted text #1]";
        assert_eq!(settle_paste(tail), SubmitState::Unverified);
    }

    /// #5699: a paste on an idle prompt is stuck; it stays a failure.
    /// Test: itself.
    #[test]
    fn settle_paste_on_an_idle_prompt_is_unsubmitted() {
        assert_eq!(
            settle_paste("❯ [Pasted text #1][Pasted text #2]"),
            SubmitState::UnsubmittedPaste
        );
    }
}
