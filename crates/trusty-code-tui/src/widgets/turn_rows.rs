//! The rows drawn from the turn view-model: folded tool groups, the live
//! row and the message queue (#12453 I2).
//!
//! Why: the terminal UI renders the same turn state as the web view and
//! `ta tui`, so every row here reads [`crate::app::TurnPane`] and none keeps
//! state of its own.
//! What: [`group_lines`] draws one folded tool group, collapsed or expanded;
//! [`panel_lines`] draws the live row (current step and elapsed mm:ss) and
//! the "Queue a message" list that sit above the input; [`draw_turn_panel`]
//! renders them into a frame; [`format_elapsed`] and [`current_step`] are
//! the pure pieces.
//! Test: `widgets::turn_rows::tests::*` (sibling `turn_rows/tests.rs`).

use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::app::{GroupView, ReplApp};
use crate::turn_view::{ToolCall, ToolStatus, Turn, TurnItem};
use crate::widgets::permission_prompt::fold_to_one_line;

/// The queue list's label (#12453 I2, AC-c).
pub const QUEUE_LABEL: &str = "Queue a message";

/// The key that expands and collapses the newest tool group.
pub const FOLD_KEY_HINT: &str = "ctrl+o";

/// Queued lines listed before the rest are counted as "… N more".
const MAX_QUEUE_ROWS: usize = 5;

/// Characters of a call's arguments or a text step shown before eliding.
const PREVIEW_MAX: usize = 60;

/// Elapsed milliseconds as `mm:ss`; minutes keep counting past 59.
///
/// Test: `widgets::turn_rows::tests::format_elapsed_pads_minutes_and_seconds`.
pub fn format_elapsed(ms: i64) -> String {
    let secs = ms.max(0) / 1000;
    format!("{:02}:{:02}", secs / 60, secs % 60)
}

/// The running turn's current step, for the live row.
///
/// Why: the live row tells the operator what the assistant is doing now
/// (#12453 I2, AC-b).
/// What: the newest running tool call as `tool: args`; else the last line
/// of trailing text; else `thinking`.
/// Test: `widgets::turn_rows::tests::current_step_names_the_running_tool_then_text_then_thinking`.
pub fn current_step(turn: &Turn) -> String {
    let running = turn
        .tool_groups()
        .flat_map(|group| group.calls().iter())
        .filter(|call| call.status() == ToolStatus::Running)
        .last();
    if let Some(call) = running {
        let args = elide(&fold_to_one_line(call.args_preview()), PREVIEW_MAX);
        return if args.is_empty() {
            call.tool().to_string()
        } else {
            format!("{}: {args}", call.tool())
        };
    }
    if let Some(TurnItem::Text { text }) = turn.items().last()
        && let Some(line) = text.lines().rev().find(|line| !line.trim().is_empty())
    {
        return elide(line.trim(), PREVIEW_MAX);
    }
    "thinking".to_string()
}

/// One folded tool group's rows.
///
/// Why: a run of calls reads as one line, "Ran 4 commands (1 failed)",
/// until the operator opens it (#12453 I2, AC-a).
/// What: collapsed, one summary row whose glyph is red when a call failed,
/// yellow while one runs and green otherwise; the newest group names the
/// fold key. Expanded, one more row per call with its status.
/// Test: `widgets::turn_rows::tests::collapsed_group_is_one_row_and_expanded_lists_each_call`.
pub fn group_lines(view: GroupView<'_>) -> Vec<Line<'static>> {
    let calls = view.group.calls();
    let glyph = if view.group.failed_calls().next().is_some() {
        Color::Red
    } else if calls.iter().any(|c| c.status() == ToolStatus::Running) {
        Color::Yellow
    } else {
        Color::Green
    };
    let dim = Style::default().add_modifier(Modifier::DIM);
    let mut header = vec![
        Span::styled("⏺ ", Style::default().fg(glyph)),
        Span::styled(
            view.group.summary().to_string(),
            Style::default().add_modifier(Modifier::BOLD),
        ),
    ];
    if view.newest {
        let verb = if view.expanded { "collapse" } else { "expand" };
        header.push(Span::styled(format!("  ({FOLD_KEY_HINT} to {verb})"), dim));
    }
    let mut lines = vec![Line::from(header)];
    if view.expanded {
        lines.extend(calls.iter().map(call_line));
    }
    lines
}

fn call_line(call: &ToolCall) -> Line<'static> {
    let dim = Style::default().add_modifier(Modifier::DIM);
    let mut spans = vec![
        Span::raw("  ⎿  "),
        Span::styled(
            call.tool().to_string(),
            Style::default().add_modifier(Modifier::BOLD),
        ),
    ];
    let args = elide(&fold_to_one_line(call.args_preview()), PREVIEW_MAX);
    if !args.is_empty() {
        spans.push(Span::styled(format!("({args})"), dim));
    }
    let (status, style) = match call.status() {
        ToolStatus::Running => (" · running…".to_string(), dim),
        ToolStatus::Succeeded => (" · ok".to_string(), dim),
        ToolStatus::Failed => {
            let reason = call
                .result_preview()
                .map(|r| elide(&fold_to_one_line(r), PREVIEW_MAX))
                .filter(|r| !r.is_empty());
            let text = match reason {
                Some(reason) => format!(" · failed: {reason}"),
                None => " · failed".to_string(),
            };
            (text, Style::default().fg(Color::Red))
        }
    };
    spans.push(Span::styled(status, style));
    Line::from(spans)
}

/// The rows above the input: the live row, then the message queue.
///
/// Why: while a turn runs the operator sees what it is doing, for how long,
/// and which typed messages wait behind it (#12453 I2, AC-b and AC-c).
/// What: with a turn active, a live row `» <step> · mm:ss` and the
/// [`QUEUE_LABEL`] row; the queued lines follow in order, numbered, at most
/// five and then a count. Queued lines still show if no turn is active.
/// Empty when there is neither a turn nor a queue.
/// Test: `widgets::turn_rows::tests::live_row_shows_the_step_and_elapsed_time`,
/// `widgets::turn_rows::tests::queue_label_lists_queued_lines_in_order`.
pub fn panel_lines(app: &ReplApp) -> Vec<Line<'static>> {
    let view = &app.turns.view;
    let queued: Vec<&str> = view.queued().collect();
    let mut lines = Vec::new();
    if let Some(turn) = view.active_turn() {
        let mut live = vec![
            Span::styled("» ", Style::default().fg(Color::Yellow)),
            Span::raw(current_step(turn)),
        ];
        if let Some(ms) = app.turns.elapsed_ms() {
            live.push(Span::styled(
                format!(" · {}", format_elapsed(ms)),
                Style::default().add_modifier(Modifier::DIM),
            ));
        }
        lines.push(Line::from(live));
    } else if queued.is_empty() {
        return lines;
    }
    lines.push(Line::from(vec![
        Span::styled(QUEUE_LABEL, Style::default().add_modifier(Modifier::BOLD)),
        Span::styled(
            " — Enter queues a line; queued lines are sent in order after this turn",
            Style::default().add_modifier(Modifier::DIM),
        ),
    ]));
    for (i, text) in queued.iter().take(MAX_QUEUE_ROWS).enumerate() {
        let shown = elide(&fold_to_one_line(text), PREVIEW_MAX);
        lines.push(Line::from(format!("  {}. {shown}", i + 1)));
    }
    if queued.len() > MAX_QUEUE_ROWS {
        lines.push(Line::from(format!(
            "  … {} more",
            queued.len() - MAX_QUEUE_ROWS
        )));
    }
    lines
}

/// Rows [`panel_lines`] needs, for the layout split.
pub fn panel_height(app: &ReplApp) -> u16 {
    u16::try_from(panel_lines(app).len()).unwrap_or(u16::MAX)
}

/// Render [`panel_lines`] into `area`.
pub fn draw_turn_panel(f: &mut ratatui::Frame, app: &ReplApp, area: Rect) {
    if area.height == 0 {
        return;
    }
    f.render_widget(Paragraph::new(panel_lines(app)), area);
}

fn elide(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    text.chars().take(max).collect::<String>() + "…"
}

#[cfg(test)]
mod tests;
