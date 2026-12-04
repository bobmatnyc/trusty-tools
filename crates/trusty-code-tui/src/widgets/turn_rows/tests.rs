//! Tests for `crate::widgets::turn_rows` (#12453 I2): the pure row builders.

use ratatui::text::Line;

use super::*;
use crate::event::ReplEvent;
use crate::turn_view::{TurnInput, TurnView};

fn text(line: &Line<'_>) -> String {
    line.spans.iter().map(|s| s.content.as_ref()).collect()
}

fn started(call_id: &str, args: &str) -> TurnInput {
    TurnInput::ToolStarted {
        call_id: call_id.to_string(),
        tool: "bash".to_string(),
        args_preview: args.to_string(),
    }
}

fn finished(call_id: &str, success: bool) -> TurnInput {
    TurnInput::ToolFinished {
        call_id: call_id.to_string(),
        tool: "bash".to_string(),
        success,
        result_preview: if success { "ok" } else { "exit 1\nmore" }.to_string(),
    }
}

#[test]
fn format_elapsed_pads_minutes_and_seconds() {
    assert_eq!(format_elapsed(0), "00:00");
    assert_eq!(format_elapsed(999), "00:00");
    assert_eq!(format_elapsed(65_000), "01:05");
    assert_eq!(format_elapsed(3_725_000), "62:05");
    assert_eq!(format_elapsed(-5_000), "00:00");
}

#[test]
fn current_step_names_the_running_tool_then_text_then_thinking() {
    let mut view = TurnView::new();
    let _ = view.submit("go");
    assert_eq!(current_step(&view.turns()[0]), "thinking");
    view.apply(TurnInput::AssistantText {
        text: "Checking.\nRunning the build.\n".to_string(),
    });
    assert_eq!(current_step(&view.turns()[0]), "Running the build.");
    view.apply(started("c1", "cargo\nbuild"));
    assert_eq!(current_step(&view.turns()[0]), "bash: cargo · build");
    view.apply(finished("c1", true));
    assert_eq!(current_step(&view.turns()[0]), "thinking");
}

#[test]
fn collapsed_group_is_one_row_and_expanded_lists_each_call() {
    let mut app = ReplApp::new("demo", "u");
    for input in [
        started("c1", "ls"),
        finished("c1", true),
        started("c2", "false"),
        finished("c2", false),
        started("c3", "sleep 9"),
    ] {
        crate::app::apply(&mut app, ReplEvent::Turn(input));
    }
    let collapsed = group_lines(app.turns.group_at(0).expect("a group row"));
    assert_eq!(collapsed.len(), 1);
    assert_eq!(
        text(&collapsed[0]),
        "⏺ Running 3 commands (1 failed)  (ctrl+o to expand)"
    );

    assert!(app.toggle_newest_fold());
    let expanded: Vec<String> = group_lines(app.turns.group_at(0).expect("a group row"))
        .iter()
        .map(text)
        .collect();
    assert_eq!(
        expanded,
        [
            "⏺ Running 3 commands (1 failed)  (ctrl+o to collapse)",
            "  ⎿  bash(ls) · ok",
            "  ⎿  bash(false) · failed: exit 1 · more",
            "  ⎿  bash(sleep 9) · running…",
        ]
    );
}

#[test]
fn live_row_shows_the_step_and_elapsed_time() {
    let mut app = ReplApp::new("demo", "u");
    assert!(panel_lines(&app).is_empty(), "nothing while idle");
    app.turns.clock = || 70_000;
    crate::app::apply(&mut app, ReplEvent::Submit("go".to_string()));
    crate::app::apply(
        &mut app,
        ReplEvent::Turn(TurnInput::TurnStarted {
            turn_id: "t-1".to_string(),
            started_at_ms: 5_000,
        }),
    );
    let lines = panel_lines(&app);
    assert_eq!(text(&lines[0]), "» thinking · 01:05");
    assert!(text(&lines[1]).starts_with(QUEUE_LABEL));
    assert_eq!(panel_height(&app), 2);
}

#[test]
fn queue_label_lists_queued_lines_in_order() {
    let mut app = ReplApp::new("demo", "u");
    crate::app::apply(&mut app, ReplEvent::Submit("first".to_string()));
    for n in 1..=7 {
        crate::app::apply(&mut app, ReplEvent::Submit(format!("queued {n}")));
    }
    let lines: Vec<String> = panel_lines(&app).iter().map(text).collect();
    assert!(lines[1].starts_with(QUEUE_LABEL), "{lines:#?}");
    assert_eq!(
        lines[2..],
        [
            "  1. queued 1",
            "  2. queued 2",
            "  3. queued 3",
            "  4. queued 4",
            "  5. queued 5",
            "  … 2 more",
        ]
    );
}
