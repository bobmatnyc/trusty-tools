//! Tests for the shared turn view-model (#12453 I1).

use super::*;

const FIXTURE: &str = include_str!("testdata/four_commands_one_failed.json");
const GOLDEN: &str = include_str!("testdata/turn_view_state.golden.json");

fn fixture() -> Vec<TurnInput> {
    serde_json::from_str(FIXTURE).expect("fixture parses as TurnInput[]")
}

fn only_group(turn: &Turn) -> &ToolGroup {
    let groups: Vec<&ToolGroup> = turn.tool_groups().collect();
    assert_eq!(groups.len(), 1, "expected one tool group: {turn:?}");
    groups[0]
}

/// A 4-call stream with one failure folds to one summary that names the
/// failed call.
#[test]
fn fixture_stream_folds_to_ran_four_commands_one_failed() {
    let mut view = TurnView::new();
    assert_eq!(
        view.submit("fix the build"),
        Ok(Submission::SendNow("fix the build".into()))
    );
    for input in fixture() {
        view.apply(input);
    }

    let turn = &view.turns()[0];
    assert_eq!(turn.status(), TurnStatus::Completed);
    let group = only_group(turn);
    assert_eq!(group.summary(), "Ran 4 commands (1 failed)");
    let failed: Vec<(&str, &str)> = group
        .failed_calls()
        .map(|call| (call.tool(), call.call_id()))
        .collect();
    assert_eq!(failed, vec![("bash", "c3")]);
    assert_eq!(
        turn.items()[0],
        TurnItem::Text {
            text: "Checking the build.".into()
        }
    );
}

/// The daemon's turn id and start land on the turn this client opened.
#[test]
fn turn_started_carries_the_wire_turn_id_and_start() {
    let mut view = TurnView::new();
    view.submit("hi").expect("non-empty");
    view.apply(TurnInput::TurnStarted {
        turn_id: "turn-9".into(),
        started_at_ms: 1_767_225_600_000,
    });
    let turn = view.active_turn().expect("running turn");
    assert_eq!(turn.turn_id(), Some("turn-9"));
    assert_eq!(turn.started_at_ms(), Some(1_767_225_600_000));
    assert_eq!(turn.prompt(), Some("hi"));
    assert_eq!(view.turns().len(), 1, "the start adopts, not duplicates");

    // A new id while a turn runs closes the old one and opens another.
    view.apply(TurnInput::TurnStarted {
        turn_id: "turn-10".into(),
        started_at_ms: 1_767_225_700_000,
    });
    assert_eq!(view.turns().len(), 2);
    assert_eq!(view.turns()[0].status(), TurnStatus::Completed);
    assert_eq!(view.turns()[1].turn_id(), Some("turn-10"));
    assert_eq!(view.turns()[1].prompt(), None);
}

/// Messages typed mid-turn are held, then released one at a time in arrival
/// order, each only after the previous turn finishes.
#[test]
fn messages_sent_mid_turn_are_released_in_order_after_it() {
    let mut view = TurnView::new();
    view.submit("first").expect("non-empty");
    assert_eq!(
        view.submit("second"),
        Ok(Submission::Queued { position: 1 })
    );
    assert_eq!(view.submit("third"), Ok(Submission::Queued { position: 2 }));
    assert_eq!(view.queued().collect::<Vec<_>>(), vec!["second", "third"]);
    assert_eq!(
        view.take_next_submission(),
        None,
        "held while the turn runs"
    );

    let done = || TurnInput::TurnFinished {
        outcome: TurnOutcome::Completed,
    };
    view.apply(done());
    assert_eq!(view.take_next_submission().as_deref(), Some("second"));
    assert_eq!(view.take_next_submission(), None, "one at a time");
    assert_eq!(view.active_turn().and_then(Turn::prompt), Some("second"));

    view.apply(done());
    assert_eq!(view.take_next_submission().as_deref(), Some("third"));
    view.apply(done());
    assert_eq!(view.take_next_submission(), None);
    let prompts: Vec<_> = view.turns().iter().filter_map(Turn::prompt).collect();
    assert_eq!(prompts, vec!["first", "second", "third"]);
}

/// With no turn active a message is sent at once and never queued.
#[test]
fn message_sent_when_idle_is_not_queued() {
    let mut view = TurnView::new();
    assert_eq!(
        view.submit("hello"),
        Ok(Submission::SendNow("hello".into()))
    );
    assert_eq!(view.queued().count(), 0);
    assert!(view.is_active(), "sending opens the turn");
    assert_eq!(view.take_next_submission(), None);
}

/// An empty message is refused: neither sent nor queued.
#[test]
fn empty_message_is_refused() {
    let mut view = TurnView::new();
    assert_eq!(view.submit("  \n"), Err(TurnViewError::EmptyMessage));
    assert!(!view.is_active());
    view.submit("busy").expect("non-empty");
    assert_eq!(view.submit(""), Err(TurnViewError::EmptyMessage));
    assert_eq!(view.queued().count(), 0);
}

/// An older daemon sends no turn start; the first input opens a turn.
#[test]
fn input_without_turn_start_opens_an_implicit_turn() {
    let mut view = TurnView::new();
    view.apply(TurnInput::ToolFinished {
        call_id: "c1".into(),
        tool: "bash".into(),
        success: true,
        result_preview: "ok".into(),
    });
    let turn = view.active_turn().expect("implicit turn");
    assert_eq!(turn.turn_id(), None);
    assert_eq!(turn.prompt(), None);
    assert_eq!(only_group(turn).summary(), "Ran 1 command");

    // A finish with no running turn changes nothing.
    view.apply(TurnInput::TurnFinished {
        outcome: TurnOutcome::Cancelled,
    });
    view.apply(TurnInput::TurnFinished {
        outcome: TurnOutcome::Completed,
    });
    assert_eq!(view.turns()[0].status(), TurnStatus::Cancelled);
}

/// A failed turn records its reason, and a call that never finished counts
/// as failed.
#[test]
fn failed_turn_marks_unfinished_calls_failed() {
    let mut view = TurnView::new();
    view.apply(TurnInput::ToolStarted {
        call_id: "c1".into(),
        tool: "bash".into(),
        args_preview: "sleep 99".into(),
    });
    assert_eq!(only_group(&view.turns()[0]).summary(), "Running 1 command");
    view.apply(TurnInput::TurnFinished {
        outcome: TurnOutcome::Failed {
            reason: "deadline".into(),
        },
    });
    let turn = &view.turns()[0];
    assert_eq!(turn.status(), TurnStatus::Failed);
    assert_eq!(turn.error(), Some("deadline"));
    assert_eq!(only_group(turn).summary(), "Ran 1 command (1 failed)");
}

/// Text between tool calls splits them into separate groups.
#[test]
fn text_between_calls_starts_a_new_group() {
    let mut view = TurnView::new();
    for (id, text) in [("c1", "a"), ("c2", "b")] {
        view.apply(TurnInput::ToolStarted {
            call_id: id.into(),
            tool: "bash".into(),
            args_preview: String::new(),
        });
        view.apply(TurnInput::AssistantText { text: text.into() });
    }
    assert_eq!(view.turns()[0].tool_groups().count(), 2);
}

/// The summary text for the singular, clean and running cases.
#[test]
fn summary_text_covers_singular_running_and_clean_runs() {
    assert_eq!(model::summary_text(1, 0, false), "Ran 1 command");
    assert_eq!(model::summary_text(3, 0, false), "Ran 3 commands");
    assert_eq!(
        model::summary_text(4, 1, false),
        "Ran 4 commands (1 failed)"
    );
    assert_eq!(
        model::summary_text(2, 1, true),
        "Running 2 commands (1 failed)"
    );
}

/// The serialized state matches the documented golden shape and reads back.
#[test]
fn state_json_shape_matches_golden() {
    let mut view = TurnView::new();
    view.submit("fix the build").expect("non-empty");
    let mut inputs = fixture();
    inputs.pop(); // keep the turn running
    for input in inputs {
        view.apply(input);
    }
    view.submit("then run clippy").expect("non-empty");

    let actual = serde_json::to_value(&view).expect("serializes");
    let golden: serde_json::Value = serde_json::from_str(GOLDEN).expect("golden parses");
    assert_eq!(actual, golden);
    let back: TurnView = serde_json::from_value(actual).expect("reads back");
    assert_eq!(back, view);
}
