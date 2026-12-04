//! Tests for [`super::TurnViewAdapter`] (#12453 I1): tcode wire envelopes
//! folded through the shared turn view-model.

use chrono::{TimeZone, Utc};
use trusty_code_tui::turn_view::{TurnInput, TurnItem, TurnOutcome, TurnStatus, TurnView};

use super::TurnViewAdapter;
use crate::events::{Event, SessionEventEnvelope, TurnStamp};

const SID: &str = "s-1";

fn stamp() -> TurnStamp {
    TurnStamp {
        turn_id: "turn-1".into(),
        started_at: Utc.timestamp_millis_opt(1_767_225_600_000).unwrap(),
    }
}

fn envelope(seq: u64, event: Event, turn: Option<TurnStamp>) -> SessionEventEnvelope {
    let mut envelope = SessionEventEnvelope::new(SID.into(), seq, Utc::now(), event);
    envelope.turn = turn;
    envelope
}

fn started(call_id: &str, tool: &str) -> Event {
    Event::ToolStarted {
        session_id: SID.into(),
        agent: "pm".into(),
        agent_id: "pm-1".into(),
        tool: tool.into(),
        call_id: call_id.into(),
        args_preview: format!("{tool} args"),
    }
}

fn finished(call_id: &str, tool: &str, success: bool) -> Event {
    Event::ToolFinished {
        session_id: SID.into(),
        agent: "pm".into(),
        agent_id: "pm-1".into(),
        tool: tool.into(),
        call_id: call_id.into(),
        success,
        result_preview: "out".into(),
    }
}

fn done(status: &str) -> Event {
    Event::SessionDone {
        session_id: SID.into(),
        status: status.into(),
    }
}

/// A run with four tool calls, one failed, as the daemon emits it.
fn wire_fixture(turn: Option<TurnStamp>) -> Vec<SessionEventEnvelope> {
    let events = vec![
        Event::PmThinking {
            session_id: SID.into(),
            text: "Checking.".into(),
        },
        started("c1", "bash"),
        finished("c1", "bash", true),
        started("c2", "read_file"),
        finished("c2", "read_file", true),
        started("c3", "bash"),
        finished("c3", "bash", false),
        started("c4", "grep"),
        finished("c4", "grep", true),
        done("finished"),
    ];
    events
        .into_iter()
        .zip(1u64..)
        .map(|(event, seq)| envelope(seq, event, turn.clone()))
        .collect()
}

fn fold(envelopes: &[SessionEventEnvelope]) -> TurnView {
    let mut adapter = TurnViewAdapter::new();
    let mut view = TurnView::new();
    for envelope in envelopes {
        for input in adapter.translate(envelope) {
            view.apply(input);
        }
    }
    view
}

/// The wire stream folds to one group that names the failed call.
#[test]
fn wire_stream_folds_to_ran_four_commands_one_failed() {
    let view = fold(&wire_fixture(Some(stamp())));

    assert_eq!(view.turns().len(), 1);
    let turn = &view.turns()[0];
    assert_eq!(turn.turn_id(), Some("turn-1"));
    assert_eq!(turn.started_at_ms(), Some(1_767_225_600_000));
    assert_eq!(turn.status(), TurnStatus::Completed);
    let group = turn.tool_groups().next().expect("one tool group");
    assert_eq!(group.summary(), "Ran 4 commands (1 failed)");
    let failed: Vec<(&str, &str)> = group
        .failed_calls()
        .map(|call| (call.tool(), call.call_id()))
        .collect();
    assert_eq!(failed, vec![("bash", "c3")]);
}

/// A `ToolError` is a failed finish carrying the error text.
#[test]
fn tool_error_is_a_failed_finish() {
    let error = Event::ToolError {
        session_id: SID.into(),
        agent: "pm".into(),
        agent_id: "pm-1".into(),
        tool: "grep".into(),
        call_id: "c4".into(),
        error: "timeout".into(),
    };
    assert_eq!(
        TurnViewAdapter::new().translate(&envelope(1, error, None)),
        vec![TurnInput::ToolFinished {
            call_id: "c4".into(),
            tool: "grep".into(),
            success: false,
            result_preview: "timeout".into(),
        }]
    );
}

/// The stamp yields exactly one `TurnStarted`, before the first event.
#[test]
fn turn_stamp_yields_one_turn_started_per_turn() {
    let mut adapter = TurnViewAdapter::new();
    let inputs: Vec<TurnInput> = wire_fixture(Some(stamp()))
        .iter()
        .flat_map(|envelope| adapter.translate(envelope))
        .collect();
    let starts = inputs
        .iter()
        .filter(|input| matches!(input, TurnInput::TurnStarted { .. }))
        .count();
    assert_eq!(starts, 1);
    assert_eq!(
        inputs[0],
        TurnInput::TurnStarted {
            turn_id: "turn-1".into(),
            started_at_ms: 1_767_225_600_000,
        }
    );
}

/// An older daemon stamps nothing; the events still fold into one turn.
#[test]
fn unstamped_envelopes_from_an_older_daemon_still_fold() {
    let view = fold(&wire_fixture(None));
    let turn = &view.turns()[0];
    assert_eq!(turn.turn_id(), None);
    assert_eq!(turn.status(), TurnStatus::Completed);
    let group = turn.tool_groups().next().expect("one tool group");
    assert_eq!(group.summary(), "Ran 4 commands (1 failed)");
}

/// `SessionDone`'s status picks the turn outcome.
#[test]
fn session_done_status_maps_to_turn_outcome() {
    let outcome = |status: &str| match TurnViewAdapter::new()
        .translate(&envelope(1, done(status), None))
        .pop()
    {
        Some(TurnInput::TurnFinished { outcome }) => outcome,
        other => panic!("expected TurnFinished, got {other:?}"),
    };
    let failed = |status: &str| TurnOutcome::Failed {
        reason: format!("the run ended with status `{status}`"),
    };
    assert_eq!(outcome("finished"), TurnOutcome::Completed);
    // #12453 (I1): resumable, not a failure (#3888).
    assert_eq!(outcome("turn_cap_exceeded"), TurnOutcome::Completed);
    assert_eq!(outcome("cancelled"), TurnOutcome::Cancelled);
    assert_eq!(outcome("failed"), failed("failed"));
    assert_eq!(outcome("deadline_exceeded"), failed("deadline_exceeded"));
}

/// #12453 (I1): a re-attach replays the ring buffer; replayed envelopes
/// (same or lower `seq`) must neither reopen the turn nor repeat its items.
#[test]
fn replayed_envelopes_yield_nothing() {
    let envelopes = wire_fixture(Some(stamp()));
    let mut twice = envelopes.clone();
    twice.extend(envelopes.iter().cloned());
    let view = fold(&twice);

    assert_eq!(view.turns().len(), 1, "{view:?}");
    let turn = &view.turns()[0];
    assert_eq!(turn.status(), TurnStatus::Completed);
    let groups: Vec<_> = turn.tool_groups().collect();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].summary(), "Ran 4 commands (1 failed)");
    let texts: Vec<&TurnItem> = turn
        .items()
        .iter()
        .filter(|item| matches!(item, TurnItem::Text { .. }))
        .collect();
    assert_eq!(
        texts,
        vec![&TurnItem::Text {
            text: "Checking.".into()
        }]
    );

    let mut adapter = TurnViewAdapter::new();
    for envelope in &envelopes {
        adapter.translate(envelope);
    }
    assert!(adapter.translate(&envelopes[3]).is_empty(), "older seq");
}
