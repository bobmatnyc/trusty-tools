//! Tests for `crate::app::turns` (#12453 I2): folded tool groups, the live
//! row's elapsed time, and the message queue, driven through the real
//! reducer and drawn through a `TestBackend`.

use std::cell::Cell;

use ratatui::Terminal;
use ratatui::backend::TestBackend;

use crate::app::{ChatRole, ReplApp, apply};
use crate::event::{KeyCode, KeyInput, KeyModifiers, ReplEvent};
use crate::model::CancelReply;
use crate::run::TuiModel;
use crate::turn_view::{TurnInput, TurnOutcome, TurnStatus};

thread_local! {
    static NOW_MS: Cell<i64> = const { Cell::new(0) };
}

fn fake_now() -> i64 {
    NOW_MS.with(Cell::get)
}

fn set_now(ms: i64) {
    NOW_MS.with(|now| now.set(ms));
}

fn app() -> ReplApp {
    let mut app = ReplApp::new("demo", "u");
    app.show_banner = false;
    app.turns.clock = fake_now;
    app
}

fn rows(app: &ReplApp) -> Vec<String> {
    let (width, height) = (80u16, 24u16);
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
    terminal
        .draw(|f| crate::layout::draw(f, app))
        .expect("draw");
    let buffer = terminal.backend().buffer().clone();
    (0..height)
        .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
        .collect()
}

fn screen(app: &ReplApp) -> String {
    rows(app).join("\n")
}

fn turn(app: &mut ReplApp, input: TurnInput) {
    apply(app, ReplEvent::Turn(input));
}

fn started(call_id: &str, args: &str) -> TurnInput {
    TurnInput::ToolStarted {
        call_id: call_id.to_string(),
        tool: "bash".to_string(),
        args_preview: args.to_string(),
    }
}

fn finished(call_id: &str, success: bool, result: &str) -> TurnInput {
    TurnInput::ToolFinished {
        call_id: call_id.to_string(),
        tool: "bash".to_string(),
        success,
        result_preview: result.to_string(),
    }
}

fn ctrl_o() -> ReplEvent {
    ReplEvent::Key(KeyInput {
        code: KeyCode::Char('o'),
        modifiers: KeyModifiers {
            ctrl: true,
            ..KeyModifiers::default()
        },
    })
}

/// Type `line` into the composer and press Enter.
fn type_and_enter(app: &mut ReplApp, line: &str) {
    app.set_input(line.to_string());
    apply(
        app,
        ReplEvent::Key(KeyInput {
            code: KeyCode::Enter,
            modifiers: KeyModifiers::default(),
        }),
    );
}

/// The terminal chunk the daemon's done event (or a failed send) produces.
fn done(app: &mut ReplApp, error: Option<&str>) {
    apply(
        app,
        ReplEvent::AssistantOutput {
            chunk: error.unwrap_or_default().to_string(),
            done: true,
            is_error: error.is_some(),
        },
    );
}

/// AC-a: a group draws as one "Ran N commands (M failed)" row; Ctrl-O shows
/// one row per call and a second Ctrl-O folds it again.
#[test]
fn tool_group_folds_to_one_row_and_ctrl_o_expands_it() {
    let mut app = app();
    apply(&mut app, ReplEvent::Submit("build it".to_string()));
    app.pending_submit = None;
    turn(&mut app, started("c1", "cargo build"));
    turn(&mut app, finished("c1", true, "ok"));
    turn(&mut app, started("c2", "cargo test"));
    turn(&mut app, finished("c2", false, "1 test failed"));
    turn(&mut app, started("c3", "git status"));
    turn(&mut app, finished("c3", true, "clean"));

    let collapsed = screen(&app);
    assert!(
        collapsed.contains("Ran 3 commands (1 failed)  (ctrl+o to expand)"),
        "{collapsed}"
    );
    assert!(!collapsed.contains("cargo test"), "{collapsed}");
    assert_eq!(app.chat.len(), 2, "the prompt and one folded group row");

    apply(&mut app, ctrl_o());
    let expanded = screen(&app);
    assert!(expanded.contains("(ctrl+o to collapse)"), "{expanded}");
    assert!(expanded.contains("bash(cargo build) · ok"), "{expanded}");
    assert!(
        expanded.contains("bash(cargo test) · failed: 1 test failed"),
        "{expanded}"
    );
    assert!(expanded.contains("bash(git status) · ok"), "{expanded}");

    apply(&mut app, ctrl_o());
    assert_eq!(screen(&app), collapsed, "a second Ctrl-O folds it again");
}

/// A finish for a call in an earlier group updates that group in place.
#[test]
fn a_finish_for_an_earlier_call_adds_no_second_row() {
    let mut app = app();
    turn(&mut app, started("c1", "sleep 5"));
    turn(
        &mut app,
        TurnInput::AssistantText {
            text: "waiting".to_string(),
        },
    );
    turn(&mut app, finished("c1", true, "done"));
    assert_eq!(app.chat.len(), 1, "one group row only");
    assert!(screen(&app).contains("Ran 1 command"));
}

/// AC-b: the live row shows the running step and mm:ss from the daemon's
/// turn start, read through an injected clock.
#[test]
fn live_row_elapsed_runs_from_the_daemon_turn_start() {
    set_now(5_000_000);
    let mut app = app();
    apply(&mut app, ReplEvent::Submit("test it".to_string()));
    turn(
        &mut app,
        TurnInput::TurnStarted {
            turn_id: "t-1".to_string(),
            started_at_ms: 1_000_000,
        },
    );
    set_now(1_000_000);
    assert!(
        screen(&app).contains("» thinking · 00:00"),
        "{}",
        screen(&app)
    );

    turn(&mut app, started("c1", "cargo test"));
    set_now(1_065_000);
    assert!(
        screen(&app).contains("» bash: cargo test · 01:05"),
        "{}",
        screen(&app)
    );
}

/// AC-b: with no daemon start, the elapsed time runs from the local open.
#[test]
fn live_row_elapsed_falls_back_to_the_local_start() {
    set_now(2_000_000);
    let mut app = app();
    apply(&mut app, ReplEvent::Submit("hi".to_string()));
    turn(
        &mut app,
        TurnInput::AssistantText {
            text: "Looking at it.\n".to_string(),
        },
    );
    set_now(2_007_900);
    assert_eq!(app.turns.elapsed_ms(), Some(7_900));
    assert!(
        screen(&app).contains("» Looking at it. · 00:07"),
        "{}",
        screen(&app)
    );
    done(&mut app, None);
    assert_eq!(app.turns.elapsed_ms(), None, "no live row once it ends");
    assert!(!screen(&app).contains("» "));
}

/// AC-c: lines typed mid-turn are listed under the label in order, and go
/// out after the turn, emptying the list.
#[test]
fn a_line_sent_mid_turn_is_queued_and_sent_after_it() {
    let mut app = app();
    type_and_enter(&mut app, "first");
    assert_eq!(app.pending_submit.take().as_deref(), Some("first"));
    type_and_enter(&mut app, "second");
    type_and_enter(&mut app, "third");
    assert!(app.pending_submit.is_none(), "nothing is sent mid-turn");
    assert_eq!(app.input_buf, "", "Enter took the line into the queue");

    let shown = rows(&app);
    let label = shown
        .iter()
        .position(|row| row.contains("Queue a message"))
        .expect("the queue label renders");
    assert!(shown[label + 1].contains("1. second"), "{shown:#?}");
    assert!(shown[label + 2].contains("2. third"), "{shown:#?}");

    done(&mut app, None);
    assert_eq!(app.pending_submit.as_deref(), Some("second"));
    assert_eq!(app.turns.view.queued().collect::<Vec<_>>(), vec!["third"]);
    assert!(app.busy, "the released line holds the next turn");
}

/// AC-c: the queue drains one message per turn, oldest first, to empty.
#[test]
fn queued_lines_drain_in_order_one_turn_at_a_time() {
    let mut app = app();
    apply(&mut app, ReplEvent::Submit("one".to_string()));
    let mut sent = vec![app.pending_submit.take().expect("sent now")];
    for line in ["two", "three", "four"] {
        apply(&mut app, ReplEvent::Submit(line.to_string()));
    }
    while app.turns.view.is_active() {
        done(&mut app, None);
        sent.extend(app.pending_submit.take());
    }
    assert_eq!(sent, ["one", "two", "three", "four"]);
    assert_eq!(app.turns.view.queued().count(), 0);
    assert!(!app.busy);
    assert!(
        !screen(&app).contains("Queue a message"),
        "the list is gone"
    );
    let echoed: Vec<&str> = app
        .chat
        .iter()
        .filter(|c| c.role == ChatRole::User)
        .map(|c| c.text.as_str())
        .collect();
    assert_eq!(echoed, ["one", "two", "three", "four"]);
}

/// Review note 1: a failed send marks the turn failed and the queue still
/// releases.
#[test]
fn a_failed_send_fails_the_turn_and_releases_the_queue() {
    let mut app = app();
    apply(&mut app, ReplEvent::Submit("first".to_string()));
    app.pending_submit = None;
    apply(&mut app, ReplEvent::Submit("second".to_string()));
    apply(&mut app, ReplEvent::Submit("third".to_string()));

    done(
        &mut app,
        Some("error: daemon returned an error (-32001): boom"),
    );

    let turns = app.turns.view.turns();
    assert_eq!(turns[0].status(), TurnStatus::Failed);
    assert_eq!(
        turns[0].error(),
        Some("error: daemon returned an error (-32001): boom")
    );
    assert_eq!(app.pending_submit.as_deref(), Some("second"));
    assert_eq!(turns[1].status(), TurnStatus::Running);
    assert_eq!(turns[1].prompt(), Some("second"));
    assert_eq!(app.turns.view.queued().collect::<Vec<_>>(), vec!["third"]);
}

/// Review note 1: a confirmed cancel ends the turn cancelled and releases
/// the queue; an unconfirmed one holds it.
#[test]
fn a_cancelled_turn_releases_the_queue() {
    let mut app = app();
    apply(&mut app, ReplEvent::Submit("long job".to_string()));
    app.pending_submit = None;
    apply(&mut app, ReplEvent::Submit("next".to_string()));
    app.on_cancel_requested();
    apply(
        &mut app,
        ReplEvent::CancelSettled(CancelReply::StillCancelling {
            detail: "busy".to_string(),
        }),
    );
    assert!(app.pending_submit.is_none(), "the run has not stopped");

    apply(&mut app, ReplEvent::CancelSettled(CancelReply::Stopped));
    assert_eq!(app.turns.view.turns()[0].status(), TurnStatus::Cancelled);
    assert_eq!(app.pending_submit.as_deref(), Some("next"));
}

/// #12453 (I2): Up mid-turn, while a line waits in the queue and another is
/// being typed, walks history only. The turn keeps running, the queue keeps
/// its line, and Ctrl-C is still what stages the cancel.
#[test]
fn apply_up_mid_turn_keeps_the_turn_and_the_queue() {
    let mut app = app();
    type_and_enter(&mut app, "long job");
    assert_eq!(app.pending_submit.take().as_deref(), Some("long job"));
    type_and_enter(&mut app, "next");
    app.set_input("draft".to_string());

    apply(
        &mut app,
        ReplEvent::Key(KeyInput {
            code: KeyCode::Up,
            modifiers: KeyModifiers::default(),
        }),
    );

    assert!(!app.pending_cancel, "Up must not cancel the running turn");
    assert!(app.busy, "the turn is still running");
    assert_eq!(app.turns.view.turns()[0].status(), TurnStatus::Running);
    assert_eq!(app.turns.view.queued().collect::<Vec<_>>(), vec!["next"]);
    assert!(app.pending_submit.is_none(), "nothing left the queue");
    assert_ne!(app.input_buf, "draft", "Up recalled a history entry");

    apply(
        &mut app,
        ReplEvent::Key(KeyInput {
            code: KeyCode::Char('c'),
            modifiers: KeyModifiers {
                ctrl: true,
                ..KeyModifiers::default()
            },
        }),
    );
    assert!(app.pending_cancel, "Ctrl-C still stages the cancel");
}

/// The daemon's own turn end, ahead of the done chunk, closes the turn with
/// the daemon's outcome; the done chunk then changes nothing.
#[test]
fn the_daemon_turn_end_keeps_its_outcome() {
    let mut app = app();
    apply(&mut app, ReplEvent::Submit("go".to_string()));
    app.pending_submit = None;
    turn(&mut app, started("c1", "make"));
    turn(
        &mut app,
        TurnInput::TurnFinished {
            outcome: TurnOutcome::Failed {
                reason: "the run ended with status `failed`".to_string(),
            },
        },
    );
    done(&mut app, Some("error: the run ended with status `failed`"));
    let turn = &app.turns.view.turns()[0];
    assert_eq!(turn.error(), Some("the run ended with status `failed`"));
    assert!(screen(&app).contains("Ran 1 command (1 failed)"));
}
