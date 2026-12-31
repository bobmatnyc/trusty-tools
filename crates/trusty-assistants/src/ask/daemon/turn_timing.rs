//! One structured timing line per daemon ask turn (#13441).
//!
//! Why: phone turns took 21-30 s from submit to final reply, and no record
//! split that time: the first model event and the first event sent to the
//! client were never logged. One line per turn makes cold and warm turns
//! comparable stage by stage.
//! What: [`TurnTiming`] starts when the daemon has read a turn's request
//! line (the submit, offset 0) and records the handler start and the final
//! reply on a monotonic clock; the first model event comes from
//! [`FirstModelEvent`], filled inside the ask. [`TurnTiming::finish`] logs
//! [`turn_timing_line`] once, at info, on every path after the request
//! parses. The line carries ids, the origin, the outcome and millisecond
//! offsets only, never the question, the reply or a tool argument.
//! Test: `super::tests::turn_timing_tests`.

use std::sync::{Arc, OnceLock};
use std::time::Instant;

use super::AskRequest;
use crate::ask::ask_timing::FirstModelEvent;
use crate::ask::owner_turns::{plain_thread_id, valid_thread_key};
use crate::ask::threads::thread_id;
use crate::ask::{AskOrigin, ThreadRef};
use crate::assistants::AssistantInstanceId;

/// Why the daemon sends no event before its reply: its wire protocol is one
/// reply line per ask (see #13419).
pub(super) const NOT_STREAMED: &str = "not_streamed";

/// How a turn ended, as the timing line names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TurnOutcome {
    /// The ask answered and the reply was written.
    Answered,
    /// The ask failed and the error reply was written.
    Error,
    /// The client left, or the daemon stopped, before the ask ended.
    Abandoned,
}

impl TurnOutcome {
    fn as_str(self) -> &'static str {
        match self {
            Self::Answered => "answered",
            Self::Error => "error",
            Self::Abandoned => "abandoned",
        }
    }
}

/// The ms offset of each stage from submit; `None` is a stage that never
/// happened, written `none`, never 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct StageOffsets {
    pub handler_start: Option<u128>,
    pub first_model_event: Option<u128>,
    pub final_reply: Option<u128>,
}

/// The ids a timing line names; neither carries message text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TurnIds {
    /// The instance; `None` when the ask failed before its engine was built.
    pub instance: Option<String>,
    /// The thread id: `thr_<16 hex>`, or the plain ask thread with its
    /// validated window key. `None` when no instance is known.
    pub thread: Option<String>,
    pub origin: Option<AskOrigin>,
}

/// One timing line:
/// `ask turn timing: instance=<id> thread=<id> origin=<o> outcome=<o>
/// submit_ms=0 handler_start_ms=<n> first_model_event_ms=<n>
/// first_client_event_ms=none first_client_event_absent=not_streamed
/// final_reply_ms=<n>[ final_reply_absent=<why>]`.
///
/// Why: #13441 — one grep-able, key=value line per turn, so a measurement
/// reads each stage without joining lines.
/// What: an absent stage reads `none`. `final_reply_absent` appears only on
/// an abandoned turn. The first client event is always absent with
/// [`NOT_STREAMED`]: the daemon's only write is the final reply.
/// Test: `super::tests::turn_timing_tests::the_line_writes_an_absent_stage_as_none`.
pub(super) fn turn_timing_line(
    ids: &TurnIds,
    outcome: TurnOutcome,
    stages: StageOffsets,
    final_absent: Option<&str>,
) -> String {
    let ms = |v: Option<u128>| v.map_or_else(|| "none".to_string(), |v| v.to_string());
    let mut line = format!(
        "ask turn timing: instance={} thread={} origin={} outcome={} submit_ms=0 \
         handler_start_ms={} first_model_event_ms={} first_client_event_ms=none \
         first_client_event_absent={NOT_STREAMED} final_reply_ms={}",
        ids.instance.as_deref().unwrap_or("none"),
        ids.thread.as_deref().unwrap_or("none"),
        origin_label(ids.origin),
        outcome.as_str(),
        ms(stages.handler_start),
        ms(stages.first_model_event),
        ms(stages.final_reply),
    );
    if let Some(why) = final_absent {
        line.push_str(" final_reply_absent=");
        line.push_str(why);
    }
    line
}

/// The wire spelling of `origin`; `none` for a request that sent none.
fn origin_label(origin: Option<AskOrigin>) -> &'static str {
    match origin {
        None => "none",
        Some(AskOrigin::Cli) => "cli",
        Some(AskOrigin::Mcp) => "mcp",
        Some(AskOrigin::Plan) => "plan",
        Some(AskOrigin::Event) => "event",
        Some(AskOrigin::Chat) => "chat",
        // #12975: the console's verified owner.
        Some(AskOrigin::ChatOwner) => "chat_owner",
        // #12797: the plan runner's finished-handoff turn.
        Some(AskOrigin::HandoffFinished) => "handoff_finished",
        // #12800: a routine check.
        Some(AskOrigin::Check) => "check",
        Some(AskOrigin::Unknown) => "unknown",
    }
}

/// The timing of one daemon ask turn, from its request read to its end.
///
/// Why: #13441 — see the module doc.
/// What: [`TurnTiming::submitted`] starts the clock and keeps the request's
/// origin and thread fields (a window key only when it is valid). The
/// handler start and instance are set once each; [`TurnTiming::finish`]
/// consumes the timing, so a turn logs at most one line.
/// Test: `super::tests::turn_timing_tests::one_turn_writes_one_ordered_timing_line_with_no_text`,
/// `super::tests::turn_timing_tests::a_provider_error_still_writes_the_line_with_outcome_error`.
#[derive(Debug)]
pub(super) struct TurnTiming {
    submitted: Instant,
    handler_start: OnceLock<Instant>,
    first_model: Arc<FirstModelEvent>,
    instance: OnceLock<AssistantInstanceId>,
    origin: Option<AskOrigin>,
    thread: Option<ThreadRef>,
    thread_key: Option<String>,
}

impl TurnTiming {
    /// Start the clock for the turn `request` asks; now is its submit.
    pub(super) fn submitted(request: &AskRequest) -> Self {
        Self {
            submitted: Instant::now(),
            handler_start: OnceLock::new(),
            first_model: Arc::default(),
            instance: OnceLock::new(),
            // #12975: the origin the turn runs as, `chat_owner` included.
            origin: request.channel_origin(),
            thread: request.thread.clone(),
            // #13441: an invalid key is refused by the ask; it is never logged.
            thread_key: request.thread_key.clone().filter(|k| valid_thread_key(k)),
        }
    }

    /// The slot the ask stores its first model event in.
    pub(super) fn first_model_slot(&self) -> Arc<FirstModelEvent> {
        Arc::clone(&self.first_model)
    }

    /// Mark now as the handler start: the ask holds the ask lock.
    pub(super) fn handler_started(&self) {
        let _ = self.handler_start.set(Instant::now());
    }

    /// Record the instance the turn's engine answers as.
    pub(super) fn instance(&self, id: &AssistantInstanceId) {
        let _ = self.instance.set(id.clone());
    }

    /// Log this turn's one timing line, at info. `replied` is when the reply
    /// was written; `None` (an abandoned turn) logs `final_absent` as why.
    pub(super) fn finish(
        self,
        outcome: TurnOutcome,
        replied: Option<Instant>,
        final_absent: Option<&str>,
    ) {
        let offset = |at: Option<Instant>| {
            at.map(|at| at.saturating_duration_since(self.submitted).as_millis())
        };
        let stages = StageOffsets {
            handler_start: offset(self.handler_start.get().copied()),
            first_model_event: offset(self.first_model.at()),
            final_reply: offset(replied),
        };
        let line = turn_timing_line(&self.ids(), outcome, stages, final_absent);
        tracing::info!("{line}");
    }

    /// The ids of this turn, as [`crate::ask::turn_for`] names its thread.
    fn ids(&self) -> TurnIds {
        let instance = self.instance.get();
        let thread = match (&self.thread, instance) {
            (Some(t), _) => Some(thread_id(t.origin, &t.key)),
            (None, Some(id)) => Some(plain_thread_id(id, self.thread_key.as_deref())),
            (None, None) => None,
        };
        TurnIds {
            instance: instance.map(ToString::to_string),
            thread,
            origin: self.origin,
        }
    }
}
