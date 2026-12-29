//! The Savings view of `tm tui`: the 14-day compression trend (#11038).
//!
//! Why: the console page and `tm savings status --days 14` show the trend; the
//! terminal must show the same figures. So it asks the daemon's
//! `savings_trend` tool over tm's socket and reads no ledger itself.
//! What: [`SavingsView`] holds the last answer and its refresh clock;
//! [`fetch_trend`] is one bounded call; [`savings_lines`] turns the answer into
//! text. No answer, compression switched off and a real zero each have a word
//! and a sentence of their own, and unknown savings read `unknown` or
//! `at least N`, as `savingsTrend.js` says them. Tokens and rows only.
//! Test: `savings_tests.rs`, `tests/tm_savings_trend_11038.rs`.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::Line,
    widgets::Paragraph,
};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::metrics_uds::{MPM_MCP_DISPATCH, tool_call, uds_result};
use crate::core::savings_status_window::RewriteState;
use crate::core::savings_trend::{SavingsTrend, SurfaceFigures, TREND_DAYS};
use crate::tui::architect::{Clock, Fetch, render::panel};
use crate::tui::theme::{Tone, badge, palette};

/// The daemon tool behind the view, the one the console page reads.
const TOOL: &str = "savings_trend";
/// Surface whose totals every whole answer carries.
const SURFACE_TM: &str = "tm";
/// Width of the label before a window total.
const LABEL_WIDTH: usize = 19;
/// Stands where a text does not fit: a cut figure would read as a smaller one.
const CUT: &str = "…";
/// Widest first column once a table is too wide; a date with its mark fits.
const NAME_WIDTH: usize = 12;
/// Bar heights for a day with rows, low to high.
const BARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

/// One fetch's result, sent from its task to the UI loop.
pub type SavingsUpdate = Result<SavingsTrend, String>;

/// What the Savings view shows, and when it asks again.
#[derive(Debug, Clone)]
pub struct SavingsView {
    /// The last answer, or why there is none.
    pub trend: Fetch<SavingsTrend>,
    clock: Clock,
}

impl Default for SavingsView {
    fn default() -> Self {
        Self {
            trend: Fetch::Waiting,
            clock: Clock::default(),
        }
    }
}

impl SavingsView {
    /// Forget the figures of an earlier visit and ask for new ones.
    ///
    /// Test: `s_opens_savings_and_esc_returns`.
    pub fn open(&mut self) {
        self.trend = Fetch::Waiting;
        self.clock.last = None;
    }

    /// Start a fetch on its own task when one is due.
    ///
    /// Why: a slow or missing daemon must hold back neither a frame nor a key.
    /// What: returns at once. At most one fetch is out, and none starts sooner
    /// than `architect::REFRESH` after the last one. Each fetch sends exactly
    /// one result, at the latest after `deadline`.
    /// Test: `a_silent_daemon_blocks_neither_keys_nor_drawing`.
    pub fn refresh(
        &mut self,
        now: Instant,
        socket: Option<PathBuf>,
        tx: &mpsc::Sender<SavingsUpdate>,
        deadline: Duration,
    ) {
        if !self.clock.due(now) {
            return;
        }
        let tx = tx.clone();
        tokio::spawn(async move {
            // A closed channel means the home screen has exited.
            let _ = tx
                .send(fetch_trend(socket.as_deref(), deadline).await)
                .await;
        });
    }

    /// Record one result. A failure replaces the figures: they are not current.
    ///
    /// Test: `a_silent_daemon_blocks_neither_keys_nor_drawing`.
    pub fn apply(&mut self, update: SavingsUpdate) {
        self.clock.in_flight = false;
        self.trend = update.map_or_else(Fetch::Failed, Fetch::Ready);
    }
}

/// One `savings_trend` call over the daemon `socket`, bounded by `deadline`.
///
/// What: every failure is an `Err` in words. A tool error is one too; a daemon
/// that does not know the tool is older than this `tm`.
/// Test: `the_trend_comes_over_the_socket_and_each_failure_has_words`.
pub async fn fetch_trend(socket: Option<&Path>, deadline: Duration) -> SavingsUpdate {
    let Some(socket) = socket else {
        return Err("the Savings view reads the daemon socket only (#10899)".to_string());
    };
    let call = tool_call(TOOL, json!({ "days": TREND_DAYS }));
    let reply = uds_result(socket, MPM_MCP_DISPATCH, call, deadline).await?;
    if let Some(error) = reply.get("error") {
        return Err(format!("{TOOL} failed: {error}"));
    }
    let text = reply
        .pointer("/result/content/0/text")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{TOOL} answered no text"))?;
    if reply.pointer("/result/isError").and_then(Value::as_bool) == Some(true) {
        return Err(if text.contains("unknown tool") {
            "the running trusty-mpm daemon is older than this tm and has no savings trend"
                .to_string()
        } else {
            text.to_string()
        });
    }
    serde_json::from_str(text).map_err(|e| format!("{TOOL} answer did not decode: {e}"))
}

/// Draw the view into `area` (everything under the screen header).
///
/// Test: `the_view_draws_its_figures_at_80_and_at_40_columns`.
pub fn render(frame: &mut Frame, area: Rect, view: &SavingsView) {
    let block = panel(&format!("Savings · last {TREND_DAYS} days"));
    let inner = block.inner(area);
    let lines = savings_lines(&view.trend, inner.width.into(), inner.height.into());
    frame.render_widget(Paragraph::new(lines).block(block), area);
}

/// The view's text for a panel of `width` by `height` cells.
///
/// Why: the states and the figures are what can be wrong, so they are plain
/// text a test can read.
/// What: the state's word and sentence, the window's totals, then one row per
/// day, newest first. When the days do not fit, the oldest are left out and
/// counted in words.
/// Test: `the_text_shows_the_figures_of_tm_savings_status`,
/// `unavailable_off_and_zero_read_differently`,
/// `unknown_savings_read_unknown_or_at_least`,
/// `a_short_panel_keeps_the_newest_days_and_counts_the_rest`.
pub fn savings_lines(
    trend: &Fetch<SavingsTrend>,
    width: usize,
    height: usize,
) -> Vec<Line<'static>> {
    let trend = match trend {
        Fetch::Waiting => return vec![Line::from("reading the savings…")],
        Fetch::Failed(why) => return unavailable(why, width),
        Fetch::Ready(trend) => trend,
    };
    if !trend.read_errors.is_empty() {
        let errors = trend.read_errors.join("; ");
        return unavailable(&format!("the ledger could not be read ({errors})"), width);
    }
    if trend.days.is_empty() || !trend.totals.contains_key(SURFACE_TM) {
        return unavailable("the answer holds no figures", width);
    }

    let total = SurfaceFigures::sum(trend.totals.values());
    let mut lines = state_lines(&trend.rewrite, total.compress_rows > 0, width);
    if total.compress_rows > 0 {
        lines.extend(total_lines(trend, &total, width));
    }
    if total.unknown_saved_rows > 0 {
        let note = format!(
            "{} of {} rows do not say what they saved. Their days read \"unknown\" or \"at least\".",
            count_text(total.unknown_saved_rows),
            count_text(total.compress_rows)
        );
        lines.extend(muted(&note, width));
    }
    if trend.days.iter().any(|day| day.opportunity_partial) {
        let note = "* The hook dropped some dry-run rows that day. The figures are not affected.";
        lines.extend(muted(note, width));
    }
    if trend.totals.len() > 1 {
        let mut rows: Vec<_> = trend.totals.iter().map(|(n, f)| (n.clone(), *f)).collect();
        rows.sort_by_key(|(name, _)| name != SURFACE_TM);
        lines.push(Line::from(""));
        lines.extend(table("Product", rows.into_iter(), width));
    }

    let days = trend.days.iter().rev().map(|day| {
        let mark = if day.opportunity_partial { "*" } else { "" };
        let figures = SurfaceFigures::sum(day.surfaces.values());
        (format!("{}{mark}", day.day), figures)
    });
    lines.push(Line::from(""));
    let mut days = table("Day (UTC)", days, width);
    let room = height.saturating_sub(lines.len());
    if days.len() > room {
        // One line for the header and one for the count of what is left out.
        let shown = room.saturating_sub(2);
        let hidden = days.len() - 1 - shown;
        days.truncate(shown + 1);
        days.extend(muted(&format!("… {hidden} older days not shown"), width));
    }
    lines.extend(days);
    lines
}

/// The state without figures: never a zero.
fn unavailable(why: &str, width: usize) -> Vec<Line<'static>> {
    notice(
        "unavailable",
        Tone::Err,
        &format!("The savings are not known: {why}."),
        width,
    )
}

/// The word and sentence for "switched off" and for a real zero; nothing when
/// the figures speak for themselves.
fn state_lines(rewrite: &RewriteState, has_rows: bool, width: usize) -> Vec<Line<'static>> {
    match (rewrite, has_rows) {
        (RewriteState::Off(day), _) => {
            let rows = if has_rows {
                "The rows below are from before that or from other callers."
            } else {
                "No tool output was compressed in this period."
            };
            notice(
                "compression off",
                Tone::Warn,
                &format!("Compression is switched off, as of {day}. {rows}"),
                width,
            )
        }
        (_, false) => notice(
            "no rows",
            Tone::Muted,
            "No tool output was compressed in this period: 0 rows, 0 tokens saved.",
            width,
        ),
        _ => Vec::new(),
    }
}

/// A badge line and its sentence. The word carries the meaning, not the colour.
fn notice(word: &str, tone: Tone, text: &str, width: usize) -> Vec<Line<'static>> {
    let mut lines = vec![Line::from(badge(word, tone))];
    lines.extend(wrapped(text, width).into_iter().map(Line::from));
    lines
}

/// The window's totals and the days as one row of bars, oldest first.
///
/// What: a value that does not fit beside its label gets a line of its own.
/// Test: `a_figure_that_does_not_fit_is_whole_or_marked`.
fn total_lines(trend: &SavingsTrend, total: &SurfaceFigures, width: usize) -> Vec<Line<'static>> {
    let p = palette();
    let accent = Style::default().fg(p.accent).add_modifier(Modifier::BOLD);
    let mut lines = Vec::new();
    let mut add = |label: &str, value: String, style: Style| {
        let beside = format!("{label:<LABEL_WIDTH$}{value}");
        if beside.chars().count() <= width {
            lines.push(Line::styled(beside, style));
        } else {
            let value = fitted(value, width.saturating_sub(2));
            lines.push(Line::styled(label.to_string(), style));
            lines.push(Line::styled(format!("  {value}"), style));
        }
    };
    let rows: Vec<u64> = trend
        .days
        .iter()
        .map(|day| SurfaceFigures::sum(day.surfaces.values()).compress_rows)
        .collect();
    let plain = Style::default();
    add("Tokens saved", saved_text(total), accent);
    add(
        "Tokens compressed",
        count_text(total.tokens_compressed),
        plain,
    );
    add("Compressed results", count_text(total.compress_rows), plain);
    add("Rows, old to new", bars(&rows), plain.fg(p.sparkline));
    lines
}

/// `text`, or [`CUT`] when it is wider than `width`.
fn fitted(text: String, width: usize) -> String {
    if text.chars().count() <= width {
        text
    } else {
        CUT.to_string()
    }
}

/// One character per day; a day without rows is a dot, not a low bar.
fn bars(rows: &[u64]) -> String {
    let most = rows.iter().copied().max().unwrap_or(0).max(1);
    let bar = |rows: u64| match rows {
        0 => '·',
        _ => {
            let step = rows.saturating_mul(BARS.len() as u64).div_ceil(most);
            BARS[(step as usize).clamp(1, BARS.len()) - 1]
        }
    };
    rows.iter().map(|&rows| bar(rows)).collect()
}

/// A header and one line per row, the figures right-aligned.
///
/// What: columns are as wide as their text. `Tokens compressed` goes first when
/// the panel is too narrow, so the saved figure stays readable. When that is
/// not enough, a long name is shortened and [`CUT`] replaces each figure that
/// does not fit.
/// Test: `the_view_draws_its_figures_at_80_and_at_40_columns`,
/// `a_figure_that_does_not_fit_is_whole_or_marked`.
fn table(
    first: &str,
    rows: impl Iterator<Item = (String, SurfaceFigures)>,
    width: usize,
) -> Vec<Line<'static>> {
    let header = [first, "Rows", "Tokens compressed", "Tokens saved"].map(str::to_string);
    let mut cells = vec![header.to_vec()];
    cells.extend(rows.map(|(name, f)| {
        vec![
            name,
            count_text(f.compress_rows),
            count_text(f.tokens_compressed),
            saved_text(&f),
        ]
    }));
    let widths = |cells: &[Vec<String>]| -> Vec<usize> {
        let columns = cells.first().map_or(0, Vec::len);
        (0..columns)
            .map(|i| {
                cells
                    .iter()
                    .map(|r| r[i].chars().count())
                    .max()
                    .unwrap_or(0)
            })
            .collect()
    };
    let too_wide = |wide: &[usize]| wide.iter().sum::<usize>() + 2 * (wide.len() - 1) > width;
    let mut wide = widths(&cells);
    if too_wide(&wide) {
        for row in &mut cells {
            row.remove(2);
        }
        wide = widths(&cells);
    }
    // #11038: the panel cuts what is too long, and a cut figure looks whole.
    if too_wide(&wide) {
        cells[0][2] = "Saved".to_string();
        for row in &mut cells {
            if row[0].chars().count() > NAME_WIDTH {
                row[0] = row[0].chars().take(NAME_WIDTH - 1).collect::<String>() + CUT;
            }
        }
        let mut room = width.saturating_sub(widths(&cells)[0]);
        for i in 1..wide.len() {
            // Two spaces before this column, and three cells for a mark in
            // each column after it.
            let cell_room = room.saturating_sub(2 + 3 * (wide.len() - 1 - i));
            for row in &mut cells {
                row[i] = fitted(std::mem::take(&mut row[i]), cell_room);
            }
            room = room.saturating_sub(2 + widths(&cells)[i]);
        }
        wide = widths(&cells);
    }
    let heading = Style::default()
        .fg(palette().muted)
        .add_modifier(Modifier::BOLD);
    cells
        .iter()
        .enumerate()
        .map(|(i, row)| {
            let mut text = format!("{:<w$}", row[0], w = wide[0]);
            for (cell, w) in row.iter().zip(wide.iter().copied()).skip(1) {
                text.push_str(&format!("  {cell:>w$}"));
            }
            match i {
                0 => Line::styled(text, heading),
                _ => Line::from(text),
            }
        })
        .collect()
}

/// Tokens saved as text: a figure, a minimum, or `unknown`.
///
/// Test: `unknown_savings_read_unknown_or_at_least`.
fn saved_text(figures: &SurfaceFigures) -> String {
    match figures.tokens_saved {
        None => "unknown".to_string(),
        Some(saved) if figures.unknown_saved_rows > 0 => format!("at least {}", count_text(saved)),
        Some(saved) => count_text(saved),
    }
}

/// A count with a comma between each three digits, as the console writes it.
///
/// Test: `the_text_shows_the_figures_of_tm_savings_status`.
fn count_text(count: u64) -> String {
    let digits = count.to_string();
    let mut text = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            text.push(',');
        }
        text.push(digit);
    }
    text
}

/// `text` as muted lines.
fn muted(text: &str, width: usize) -> Vec<Line<'static>> {
    let style = Style::default().fg(palette().muted);
    wrapped(text, width)
        .into_iter()
        .map(|line| Line::styled(line, style))
        .collect()
}

/// Break `text` at spaces into lines of at most `width` characters; a longer
/// word is cut. The caller needs the line count, which `Paragraph` keeps.
///
/// Test: `unavailable_off_and_zero_read_differently`.
fn wrapped(text: &str, width: usize) -> Vec<String> {
    let mut lines = vec![String::new()];
    for word in text.split_whitespace() {
        let word: Vec<char> = word.chars().collect();
        for piece in word.chunks(width.max(1)) {
            let piece: String = piece.iter().collect();
            match lines.last_mut() {
                Some(line) if line.is_empty() => *line = piece,
                Some(line) if line.chars().count() + piece.chars().count() < width => {
                    line.push(' ');
                    line.push_str(&piece);
                }
                _ => lines.push(piece),
            }
        }
    }
    lines
}
