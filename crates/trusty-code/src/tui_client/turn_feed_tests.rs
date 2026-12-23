//! Tests for [`super::TurnFeed`] and the overlap retry (#12453 I2).

use std::cell::Cell;
use std::time::Duration;

use chrono::{DateTime, TimeZone, Utc};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use trusty_code_tui::ReplEvent;
use trusty_code_tui::turn_view::{TurnInput, TurnOutcome};

use super::{TurnFeed, is_overlap_rejection, retry_on_overlap};
use crate::events::{Event, SessionEventEnvelope, TurnStamp};
use crate::tui_client::error::EngineError;

const SID: &str = "s-1";

fn at(ms: i64) -> DateTime<Utc> {
    Utc.timestamp_millis_opt(ms)
        .single()
        .expect("a valid instant")
}

fn stamp(turn_id: &str, started_ms: i64) -> Option<TurnStamp> {
    Some(TurnStamp {
        turn_id: turn_id.into(),
        started_at: at(started_ms),
    })
}

fn envelope(seq: u64, event: Event, turn: Option<TurnStamp>) -> SessionEventEnvelope {
    let mut envelope = SessionEventEnvelope::new(SID.into(), seq, Utc::now(), event);
    envelope.turn = turn;
    envelope
}

fn message(text: &str) -> Event {
    Event::Message {
        session_id: SID.into(),
        text: text.into(),
    }
}

fn done() -> Event {
    Event::SessionDone {
        session_id: SID.into(),
        status: "finished".into(),
    }
}

fn drain(rx: &mut UnboundedReceiver<ReplEvent>) -> Vec<ReplEvent> {
    std::iter::from_fn(|| rx.try_recv().ok()).collect()
}

fn overlap() -> EngineError {
    EngineError::Rpc {
        code: -32003,
        message: "session s-1 already has a task running".into(),
        data: None,
    }
}

/// Tool events become turn inputs only; no per-call card is sent.
#[test]
fn tool_events_reach_the_tui_as_turn_inputs_only() {
    let mut feed = TurnFeed::new();
    let (tx, mut rx) = unbounded_channel();
    let started = Event::ToolStarted {
        session_id: SID.into(),
        agent: "pm".into(),
        agent_id: "pm-1".into(),
        tool: "bash".into(),
        call_id: "c1".into(),
        args_preview: "ls".into(),
    };
    let errored = Event::ToolError {
        session_id: SID.into(),
        agent: "pm".into(),
        agent_id: "pm-1".into(),
        tool: "bash".into(),
        call_id: "c1".into(),
        error: "boom".into(),
    };
    assert!(!feed.forward(envelope(1, started, stamp("t-1", 1_000)), &tx));
    assert!(!feed.forward(envelope(2, errored, stamp("t-1", 1_000)), &tx));
    assert_eq!(
        drain(&mut rx),
        vec![
            ReplEvent::Turn(TurnInput::TurnStarted {
                turn_id: "t-1".into(),
                started_at_ms: 1_000,
            }),
            ReplEvent::Turn(TurnInput::ToolStarted {
                call_id: "c1".into(),
                tool: "bash".into(),
                args_preview: "ls".into(),
            }),
            ReplEvent::Turn(TurnInput::ToolFinished {
                call_id: "c1".into(),
                tool: "bash".into(),
                success: false,
                result_preview: "boom".into(),
            }),
        ]
    );
}

/// A context-budget event reports its overhead share as context use.
#[test]
fn context_budget_reports_context_use() {
    let mut feed = TurnFeed::new();
    let (tx, mut rx) = unbounded_channel();
    let budget = Event::ContextBudget {
        session_id: SID.into(),
        context_window_tokens: 200_000,
        overhead_tokens: 84_000,
        overhead_cap_tokens: 80_000,
        working_context_pct: 58,
        overhead_pct: 42,
        within_budget: false,
        compaction_fired: false,
        compaction_rounds: 0,
    };
    assert!(!feed.forward(envelope(1, budget, None), &tx));
    assert_eq!(
        drain(&mut rx),
        vec![ReplEvent::ContextUsage { used_pct: 42 }]
    );
}

/// The second turn's stream resumes past the first turn's events, and a
/// tail of the first run that arrives late cannot end the second turn.
#[test]
fn a_second_turn_skips_the_first_turns_replay() {
    let mut feed = TurnFeed::new();
    let (tx, mut rx) = unbounded_channel();
    feed.begin_turn(at(900));
    let first = [
        envelope(1, message("one"), stamp("t-1", 1_000)),
        envelope(2, done(), stamp("t-1", 1_000)),
    ];
    assert!(!feed.forward(first[0].clone(), &tx));
    assert!(feed.forward(first[1].clone(), &tx), "turn one ends");
    assert_eq!(feed.after_seq(), Some(2));
    drain(&mut rx);

    feed.begin_turn(at(5_000));
    for replayed in first {
        assert!(!feed.forward(replayed, &tx), "a replay is not forwarded");
    }
    let late_tail = envelope(3, done(), stamp("t-1", 1_000));
    assert!(!feed.forward(late_tail, &tx), "the old run's end is stale");
    assert!(drain(&mut rx).is_empty());

    assert!(!feed.forward(envelope(4, message("two"), stamp("t-2", 5_010)), &tx));
    assert!(feed.forward(envelope(5, done(), stamp("t-2", 5_010)), &tx));
    let events = drain(&mut rx);
    assert_eq!(
        events[0],
        ReplEvent::Turn(TurnInput::TurnStarted {
            turn_id: "t-2".into(),
            started_at_ms: 5_010,
        })
    );
    assert!(events.contains(&ReplEvent::Turn(TurnInput::TurnFinished {
        outcome: TurnOutcome::Completed,
    })));
}

/// Review note 4: a new session's feed starts over, so its seq 1 counts.
#[test]
fn a_new_feed_translates_a_restarted_seq() {
    let mut feed = TurnFeed::new();
    let (tx, mut rx) = unbounded_channel();
    assert!(!feed.forward(envelope(10, message("old"), None), &tx));
    assert!(!feed.forward(envelope(1, message("new"), None), &tx));
    assert_eq!(drain(&mut rx).len(), 2, "seq 10 alone; seq 1 was dropped");

    let mut feed = TurnFeed::new();
    assert!(!feed.forward(envelope(1, message("new"), None), &tx));
    assert!(
        drain(&mut rx).contains(&ReplEvent::Turn(TurnInput::AssistantText {
            text: "new".into()
        }))
    );
}

#[test]
fn only_the_overlap_refusal_is_retryable() {
    assert!(is_overlap_rejection(&overlap()));
    let other_code = EngineError::Rpc {
        code: -32007,
        message: "session s-1 already has a task running".into(),
        data: None,
    };
    let other_message = EngineError::Rpc {
        code: -32003,
        message: "session s-1 is already terminal".into(),
        data: None,
    };
    assert!(!is_overlap_rejection(&other_code));
    assert!(!is_overlap_rejection(&other_message));
    assert!(!is_overlap_rejection(&EngineError::NoSession));
}

/// Review note 5: a send that raced the previous run's end succeeds on retry.
#[tokio::test]
async fn an_overlap_rejection_is_retried_then_succeeds() {
    let calls = Cell::new(0u32);
    let result = retry_on_overlap(
        || {
            calls.set(calls.get() + 1);
            let n = calls.get();
            async move { if n < 3 { Err(overlap()) } else { Ok(n) } }
        },
        5,
        Duration::ZERO,
    )
    .await;
    assert_eq!(result.expect("the third attempt succeeds"), 3);
}

/// The retry gives up after its budget, and never retries another error.
#[tokio::test]
async fn overlap_retries_are_bounded() {
    let calls = Cell::new(0u32);
    let result: Result<(), EngineError> = retry_on_overlap(
        || {
            calls.set(calls.get() + 1);
            async { Err(overlap()) }
        },
        3,
        Duration::ZERO,
    )
    .await;
    assert!(result.as_ref().is_err_and(is_overlap_rejection));
    assert_eq!(calls.get(), 4, "one attempt plus three retries");

    calls.set(0);
    let result: Result<(), EngineError> = retry_on_overlap(
        || {
            calls.set(calls.get() + 1);
            async { Err(EngineError::NoSession) }
        },
        3,
        Duration::ZERO,
    )
    .await;
    assert!(matches!(result, Err(EngineError::NoSession)));
    assert_eq!(calls.get(), 1);
}
