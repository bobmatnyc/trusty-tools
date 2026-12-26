//! #11038: the Savings view over stub sockets, and what its text says.
//! Hermetic: temp directories, stub peers and a test backend.

use std::io::Write as _;
use std::path::Path;
use std::time::{Duration, Instant};

use chrono::NaiveDate;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::analyze_probe_tests::{DEADLINE, Peer, serve, socket_dir};
use super::render::{HOME_HINT, render};
use super::savings::{fetch_trend, savings_lines};
use super::state::{HomeState, View, handle_key};
use crate::core::savings::savings_log_in;
use crate::core::savings_status::{GroupBy, fold_status};
use crate::core::savings_status_window::window_totals;
use crate::core::savings_trend::{SavingsTrend, SavingsTrendCache, SurfaceFigures};
use crate::tui::architect::{Fetch, REFRESH};

/// A `compress` row of `day`; `saved` is a JSON number or `null`.
fn row(day: &str, before: u64, saved: &str) -> String {
    format!(
        r#"{{"ts":"{day}T01:00:00Z","session_id":"s1","technique":"compress","cost_saved_usd":0.0,"basis":"b","tokens_before":{before},"tokens_saved":{saved}}}"#
    )
}

fn today() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 11, 20).expect("date")
}

/// The daemon's trend over a ledger of `rows` under `root`.
fn trend_of(root: &Path, rows: &[String]) -> SavingsTrend {
    let path = savings_log_in(root);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    let mut file = std::fs::File::create(&path).expect("ledger");
    for row in rows {
        writeln!(file, "{row}").expect("row");
    }
    SavingsTrendCache::default().trend(root, 14, today()).0
}

/// [`trend_of`] over a throwaway root.
fn trend(rows: &[String]) -> SavingsTrend {
    let dir = tempfile::tempdir().expect("tmp");
    trend_of(dir.path(), rows)
}

/// The view's lines for `trend`, in a panel of `width` by `height`.
fn text_in(trend: SavingsTrend, width: usize, height: usize) -> Vec<String> {
    savings_lines(&Fetch::Ready(trend), width, height)
        .iter()
        .map(|line| line.to_string())
        .collect()
}

fn text(trend: SavingsTrend) -> Vec<String> {
    text_in(trend, 78, 60)
}

/// The words of the line that starts with `start`.
fn words<'a>(lines: &'a [String], start: &str) -> Vec<&'a str> {
    lines
        .iter()
        .find(|line| line.starts_with(start))
        .unwrap_or_else(|| panic!("no line starts with {start:?}: {lines:#?}"))
        .split_whitespace()
        .collect()
}

fn press(state: &mut HomeState, code: KeyCode) {
    handle_key(
        state,
        KeyEvent::new(code, KeyModifiers::NONE),
        Instant::now(),
    );
}

/// The whole screen as text, one line per row.
fn screen(state: &HomeState, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("test backend");
    terminal.draw(|f| render(f, state)).expect("draw");
    let buffer = terminal.backend().buffer();
    buffer
        .content()
        .chunks(width.into())
        .map(|row| row.iter().map(|c| c.symbol()).collect::<String>() + "\n")
        .collect()
}

/// AC1 for the terminal: the text holds the figures of `tm savings status
/// --days 14`, for the window and for each day.
#[test]
fn the_text_shows_the_figures_of_tm_savings_status() {
    let dir = tempfile::tempdir().expect("tmp");
    let root = dir.path();
    let trend = trend_of(
        root,
        &[
            row("2026-11-20", 1_234_567, "1000000"),
            row("2026-11-20", 500, "250"),
            row("2026-11-07", 100, "40"),
            row("2026-11-06", 9, "5"),
        ],
    );
    let lines = text(trend);

    let report = fold_status(root, GroupBy::Tool, 14, today());
    let cli = window_totals(&report).groups.values().fold([0; 3], |t, g| {
        [
            t[0] + g.compress_rows.unwrap_or(0),
            t[1] + g.tokens_compressed.unwrap_or(0),
            t[2] + g.tokens_saved.unwrap_or(0),
        ]
    });
    assert_eq!(cli, [3, 1_235_167, 1_000_290]);
    assert!(
        lines.contains(&"Tokens saved       1,000,290".to_string()),
        "{lines:#?}"
    );
    assert!(
        lines.contains(&"Tokens compressed  1,235,167".to_string()),
        "{lines:#?}"
    );
    assert!(
        lines.contains(&"Compressed results 3".to_string()),
        "{lines:#?}"
    );
    assert!(
        lines.contains(&"Rows, old to new   ▄············█".to_string()),
        "{lines:#?}"
    );

    assert_eq!(
        words(&lines, "2026-11-20"),
        ["2026-11-20", "2", "1,235,067", "1,000,250"]
    );
    assert_eq!(words(&lines, "2026-11-13"), ["2026-11-13", "0", "0", "0"]);
    assert_eq!(
        words(&lines, "2026-11-07"),
        ["2026-11-07", "1", "100", "40"]
    );
    let days = lines.iter().filter(|l| l.starts_with("2026-")).count();
    assert_eq!(days, 14, "the 14 days of the command: {lines:#?}");
    let position = |day: &str| lines.iter().position(|l| l.starts_with(day));
    assert!(
        position("2026-11-20") < position("2026-11-07"),
        "newest first"
    );
    let all = lines.join("\n");
    assert!(!all.contains('$') && !all.contains("unknown"), "{all}");
}

/// The three states each have their own word and sentence, without colour.
#[test]
fn unavailable_off_and_zero_read_differently() {
    let zero = text(trend(&[])).join("\n");
    assert!(zero.contains(" NO ROWS "), "{zero}");
    assert!(zero.contains("0 rows, 0 tokens saved."), "{zero}");

    let off = |rows: &[String]| {
        let mut trend = serde_json::to_value(trend(rows)).expect("JSON");
        trend["rewrite"] = json!({"state": "off", "as_of": "2026-11-20"});
        text(serde_json::from_value(trend).expect("a trend")).join(" ")
    };
    let empty = off(&[]);
    assert!(empty.contains(" COMPRESSION OFF "), "{empty}");
    assert!(empty.contains("switched off, as of 2026-11-20."), "{empty}");
    assert!(!empty.contains("NO ROWS"), "{empty}");
    let older = off(&[row("2026-11-19", 10, "4")]);
    assert!(older.contains("The rows below are from before"), "{older}");
    assert!(older.contains("Tokens saved       4"), "{older}");

    let mut unreadable = trend(&[]);
    unreadable.read_errors = vec!["savings ledger: permission denied".to_string()];
    let failed = Fetch::Failed("no answer after 10s".to_string());
    let failed: Vec<String> = savings_lines(&failed, 30, 20)
        .iter()
        .map(|line| line.to_string())
        .collect();
    assert!(
        failed.iter().all(|line| line.chars().count() <= 30),
        "{failed:#?}"
    );
    for (shown, why) in [
        (text(unreadable).join(" "), "permission denied"),
        (failed.join(" "), "no answer after 10s"),
    ] {
        assert!(shown.contains(" UNAVAILABLE "), "{shown}");
        assert!(shown.contains(why), "{shown}");
        assert!(!shown.contains("Tokens saved"), "no figure at all: {shown}");
    }
}

/// Unknown savings are never a 0: a day without a known row reads `unknown`,
/// one with some reads `at least N`, and so does the window.
#[test]
fn unknown_savings_read_unknown_or_at_least() {
    let lines = text(trend(&[
        row("2026-11-18", 100, "null"),
        row("2026-11-19", 100, "null"),
        row("2026-11-19", 50, "30"),
    ]));
    assert!(
        lines.contains(&"Tokens saved       at least 30".to_string()),
        "{lines:#?}"
    );
    assert_eq!(words(&lines, "2026-11-18")[3..], ["unknown"]);
    assert_eq!(words(&lines, "2026-11-19")[3..], ["at", "least", "30"]);
    assert_eq!(words(&lines, "2026-11-20")[3..], ["0"], "a real zero");
    assert!(
        lines
            .join(" ")
            .contains("2 of 3 rows do not say what they saved"),
        "{lines:#?}"
    );
}

/// A low terminal never drops the newest day without a word.
#[test]
fn a_short_panel_keeps_the_newest_days_and_counts_the_rest() {
    let rows = [row("2026-11-20", 10, "4")];
    let lines = text_in(trend(&rows), 78, 12);
    assert_eq!(lines.len(), 12, "{lines:#?}");
    assert!(
        lines.iter().any(|l| l.starts_with("2026-11-20")),
        "{lines:#?}"
    );
    let shown = lines.iter().filter(|l| l.starts_with("2026-")).count();
    assert_eq!(shown, 5, "{lines:#?}");
    assert_eq!(lines[11], "… 9 older days not shown");
}

#[test]
fn the_view_draws_its_figures_at_80_and_at_40_columns() {
    let mut state = HomeState {
        view: View::Savings,
        ..HomeState::default()
    };
    state.savings.apply(Ok(trend(&[
        row("2026-11-20", 1_234_567, "null"),
        row("2026-11-20", 1_234_567, "1000000"),
    ])));
    let wide = screen(&state, 80, 24);
    assert!(wide.contains("Savings · last 14 days"), "{wide}");
    assert!(wide.contains("Tokens compressed  2,469,134"), "{wide}");
    assert!(
        wide.contains("2026-11-20     2          2,469,134"),
        "{wide}"
    );
    assert!(wide.contains("[Esc] home  [q] quit"), "{wide}");

    let narrow = screen(&state, 40, 30);
    assert!(
        narrow.contains("Tokens saved       at least 1,000,000"),
        "{narrow}"
    );
    assert!(
        narrow.contains("2026-11-20     2  at least 1,000,000"),
        "{narrow}"
    );
    // The home screen names every key, whole from 70 columns on.
    let home = screen(&HomeState::default(), 70, 24);
    assert!(home.contains(HOME_HINT), "{home}");
    assert!(HOME_HINT.ends_with("[s] savings  [q] quit"));
}

/// A figure cut at the panel's edge would read as a smaller one. It is whole,
/// or `…` stands in its place, down to a terminal of 30 columns.
#[test]
fn a_figure_that_does_not_fit_is_whole_or_marked() {
    let mut trend = trend(&[
        row("2026-11-20", 100_000_000, "null"),
        row("2026-11-20", 100_000_000, "100000000"),
        row("2026-11-19", 50, "0"),
    ]);
    let figures = "0 1 2 3 50 100,000,000 200,000,000 200,000,050";
    for width in 28..=78 {
        let lines = text_in(trend.clone(), width, 60);
        for line in &lines {
            assert!(line.chars().count() <= width, "{width}: {line:?}");
            for word in line.split_whitespace() {
                let figure = word.starts_with(|c: char| c.is_ascii_digit());
                assert!(
                    !figure || word.contains('-') || figures.split(' ').any(|f| f == word),
                    "{width}: {word:?} is no figure of the trend"
                );
            }
        }
        let all = lines.join("\n");
        assert!(all.contains("at least 100,000,000"), "{width}: {all}");
        assert!(all.contains("200,000,050"), "{width}: {all}");
    }
    let mut state = HomeState {
        view: View::Savings,
        ..HomeState::default()
    };
    state.savings.apply(Ok(trend.clone()));
    let narrow = screen(&state, 30, 40);
    assert!(narrow.contains("  at least 100,000,000"), "{narrow}");
    assert!(narrow.contains("2026-11-20     2      …"), "{narrow}");
    assert!(narrow.contains("2026-11-19     1      0"), "{narrow}");

    // A long name never pushes a figure out of the panel unseen.
    let mut figures = SurfaceFigures::sum(trend.totals.values());
    figures.compress_rows = 12_345_678;
    trend
        .totals
        .insert("a-product-name-24-chars-".to_string(), figures);
    let lines = text_in(trend, 28, 60);
    assert_eq!(
        words(&lines, "a-product"),
        ["a-product-n…", "12,345,678", "…"]
    );
}

#[test]
fn s_opens_savings_and_esc_returns() {
    let mut state = HomeState::default();
    state.savings.apply(Ok(trend(&[])));
    press(&mut state, KeyCode::Char('s'));
    assert_eq!(state.view, View::Savings);
    // Figures of an earlier visit are not shown as today's.
    assert_eq!(state.savings.trend, Fetch::Waiting);
    press(&mut state, KeyCode::Esc);
    assert_eq!(state.view, View::Home);
    assert!(!state.should_exit);
}

/// One JSON-RPC answer whose result is the MCP envelope `reply`, leaked so the
/// stub peer can hold it for the test's life.
fn answer(reply: Value) -> Peer {
    let frame = json!({"jsonrpc": "2.0", "id": 1, "result": reply}).to_string() + "\n";
    Peer::Reply(Box::leak(frame.into_boxed_str()).as_bytes())
}

/// The MCP envelope of a tool answer.
fn tool_answer(text: &str, is_error: bool) -> Peer {
    answer(json!({"jsonrpc": "2.0", "id": 1, "result": {
        "content": [{"type": "text", "text": text}], "isError": is_error}}))
}

#[tokio::test]
async fn the_trend_comes_over_the_socket_and_each_failure_has_words() {
    let sent = trend(&[row("2026-11-20", 100, "null")]);
    let body = serde_json::to_string(&sent).expect("JSON");
    let (_dir, socket) = socket_dir();
    serve(&socket, tool_answer(&body, false));
    assert_eq!(fetch_trend(Some(&socket), DEADLINE).await, Ok(sent));

    let failures = [
        (
            tool_answer("unknown tool: savings_trend", true),
            "older than this tm",
        ),
        (tool_answer("the disk is gone", true), "the disk is gone"),
        (tool_answer("{}", false), "did not decode"),
        (
            answer(json!({"error": {"message": "no backend"}})),
            "no backend",
        ),
        (answer(json!({})), "no text"),
        (Peer::HangUp, "mpm.mcp.dispatch"),
    ];
    for (peer, want) in failures {
        let (_dir, socket) = socket_dir();
        serve(&socket, peer);
        let error = fetch_trend(Some(&socket), DEADLINE).await.expect_err(want);
        assert!(error.contains(want), "{want:?}: {error}");
    }
    let (_dir, nobody) = socket_dir();
    assert!(fetch_trend(Some(&nobody), DEADLINE).await.is_err());
    assert!(fetch_trend(None, DEADLINE).await.is_err());
}

/// A daemon that takes the call and never answers: keys and frames go on, no
/// second call starts, and the deadline ends in "unavailable".
#[tokio::test]
async fn a_silent_daemon_blocks_neither_keys_nor_drawing() {
    let (_dir, socket) = socket_dir();
    serve(&socket, Peer::Hold);
    let (tx, mut rx) = mpsc::channel(4);
    let deadline = Duration::from_millis(200);
    let mut state = HomeState::default();
    press(&mut state, KeyCode::Char('s'));

    let start = Instant::now();
    let ask = |state: &mut HomeState, now| {
        state
            .savings
            .refresh(now, Some(socket.clone()), &tx, deadline);
    };
    ask(&mut state, start);
    ask(&mut state, start + 3 * REFRESH);
    assert!(rx.try_recv().is_err(), "the call runs on its own task");
    assert!(screen(&state, 80, 24).contains("reading the savings"));
    press(&mut state, KeyCode::Esc);
    assert_eq!(state.view, View::Home);
    press(&mut state, KeyCode::Char('s'));

    let update = tokio::time::timeout(DEADLINE, rx.recv())
        .await
        .expect("the deadline ends the call")
        .expect("open channel");
    state.savings.apply(update);
    assert!(rx.try_recv().is_err(), "one call at a time");
    assert!(screen(&state, 80, 24).contains(" UNAVAILABLE "));

    // Answered: the next call waits for the shared refresh interval.
    let now = Instant::now();
    ask(&mut state, now);
    let update = tokio::time::timeout(DEADLINE, rx.recv()).await;
    state
        .savings
        .apply(update.expect("a result").expect("open channel"));
    ask(&mut state, now + REFRESH / 2);
    assert!(
        tokio::time::timeout(2 * deadline, rx.recv()).await.is_err(),
        "no call before the interval has passed"
    );
    ask(&mut state, now + REFRESH);
    assert!(tokio::time::timeout(DEADLINE, rx.recv()).await.is_ok());
}
