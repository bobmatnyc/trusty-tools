//! Tests for the `tm savings status` fold (#11033).

use super::*;
use chrono::NaiveDate;

fn day(s: &str) -> NaiveDate {
    NaiveDate::parse_from_str(s, "%Y-%m-%d").expect("date")
}

fn write(path: &Path, lines: &[&str]) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, lines.join("\n")).expect("write");
}

#[allow(clippy::too_many_arguments)] // a row-literal builder
fn opp(
    ts: &str,
    sid: &str,
    event: &str,
    tool_type: &str,
    tool: &str,
    ret: u64,
    would: u64,
    reason: &str,
) -> String {
    format!(
        r#"{{"ts":"{ts}","session_id":"{sid}","event":"{event}","tool_type":"{tool_type}","tool_name":"{tool}","bytes_returned":{ret},"bytes_scanned":{ret},"would_compress_bytes":{would},"skip_reason":"{reason}"}}"#
    )
}

/// Fixture: two opportunity rows (bash, two skip reasons), one tagged compress
/// row, one old-format compress row with no `tokens_before`/`tool_type`, one
/// non-compress row, a marker row and a torn line.
fn fixture(root: &Path) {
    let a = opp(
        "2026-11-19T01:00:00Z",
        "s1",
        "PostToolUse",
        "bash",
        "cargo",
        4_000,
        1_000,
        "compressed",
    );
    let b = opp(
        "2026-11-19T02:00:00Z",
        "s2",
        "PostToolUse",
        "bash",
        "for i",
        800,
        800,
        "chained",
    );
    let c = opp(
        "2026-11-19T03:00:00Z",
        "s2",
        "PostToolUse",
        "bash",
        "git log",
        400,
        400,
        "chained",
    );
    write(
        &opportunity_dir_in(root).join("2026-11-19.jsonl"),
        &[
            &a,
            &b,
            &c,
            r#"{"ts":"t","event":"day_full","day_cap_bytes":8}"#,
            "{torn",
        ],
    );
    write(
        &savings_log_in(root),
        &[
            r#"{"ts":"2026-11-19T01:00:01Z","session_id":"s1","technique":"compress","tokens_saved":750,"tokens_before":1000,"cost_saved_usd":0.0,"basis":"x","model_source":"statusline","tool_type":"bash","tool_name":"cargo"}"#,
            r#"{"ts":"2026-11-19T05:00:00Z","session_id":"s9","technique":"compress","tokens_saved":40,"cost_saved_usd":0.0,"basis":"old"}"#,
            r#"{"ts":"2026-11-19T06:00:00Z","session_id":"s1","technique":"instruction-compression","tokens_saved":99,"tokens_before":500,"cost_saved_usd":0.0,"basis":"x"}"#,
            r#"{"ts":"2026-10-01T00:00:00Z","session_id":"s1","technique":"compress","tokens_saved":5,"tokens_before":9,"cost_saved_usd":0.0,"basis":"out of window","tool_type":"bash"}"#,
        ],
    );
}

#[test]
fn fold_reports_seen_compressed_saved_and_skip_split() {
    let dir = tempfile::tempdir().expect("tmp");
    fixture(dir.path());
    let report = fold_status(dir.path(), GroupBy::Tool, 2, day("2026-11-20"));
    assert_eq!(report.days.len(), 2);
    assert_eq!(report.days[0].day, "2026-11-20");
    assert!(report.days[0].groups.is_empty());
    let d = &report.days[1];
    let bash = &d.groups["bash"];
    assert_eq!(bash.tokens_seen, 1_300, "5200 B / 4");
    assert_eq!(bash.would_save_tokens_upper_bound, 750, "3000 B / 4");
    assert_eq!(bash.compress_rows, 1);
    assert_eq!(bash.tokens_compressed, 1_000);
    assert_eq!(bash.tokens_saved, 750);
    let share = bash.share_compressed_pct.expect("share");
    assert!((share - 76.92).abs() < 0.01, "{share}");
    assert_eq!(bash.skip_reasons["chained"], 2);
    assert_eq!(bash.skip_reasons["compressed"], 1);
    assert_eq!(d.compress_sessions, 2, "s1 and s9");
    assert_eq!(d.opportunity_sessions, 2, "s1 and s2");
}

#[test]
fn old_format_savings_row_folds_as_unattributed() {
    let dir = tempfile::tempdir().expect("tmp");
    fixture(dir.path());
    let report = fold_status(dir.path(), GroupBy::Tool, 2, day("2026-11-20"));
    let old = &report.days[1].groups[UNATTRIBUTED];
    assert_eq!(old.compress_rows, 1);
    assert_eq!(old.tokens_saved, 40);
    assert_eq!(old.tokens_compressed, 0);
    assert_eq!(report.unattributed_rows, 1);
}

#[test]
fn dropped_marker_marks_the_day_undercounted() {
    let dir = tempfile::tempdir().expect("tmp");
    fixture(dir.path());
    std::fs::write(
        opportunity_dir_in(dir.path()).join("2026-11-19.dropped"),
        "...",
    )
    .expect("w");
    let report = fold_status(dir.path(), GroupBy::Tool, 2, day("2026-11-20"));
    assert!(report.days[1].undercounted);
    assert_eq!(report.days[1].dropped_rows, 3);
    assert!(!report.days[0].undercounted);
    assert!(render_text(&report).contains(
        "opportunity ledger: 3 dry-run rows dropped (day cap); savings totals are not affected"
    ));
}

/// #10973: rows are grouped by the subagent the hook event named; a row from
/// before the field existed is `unknown`, never dropped. An `Agent` call's
/// result repeats its subagent's `SubagentStop`, so it keeps its own group.
#[test]
fn subagent_grouping_names_the_agent_and_keeps_old_rows_as_unknown() {
    let dir = tempfile::tempdir().expect("tmp");
    let ts = "2026-11-19T01:00:00Z";
    let row = |event, tool_type, tool| opp(ts, "s1", event, tool_type, tool, 400, 400, "no_gain");
    let named = |row: String, agent: &str| row.replace('}', &format!(r#","agent":"{agent}"}}"#));
    let rows = [
        named(row("SubagentStop", "subagent", "SubagentStop"), "qa"),
        named(row("PostToolUse", "bash", "ls"), "qa"),
        named(row("PostToolUse", "subagent", "Agent"), "qa"),
        named(row("PostToolUse", "read", "Read"), "main"),
        row("SubagentStop", "subagent", "SubagentStop"),
        row("PostToolUse", "bash", "ls"),
        row("PostToolUse", "subagent", "Agent"),
    ];
    let lines: Vec<&str> = rows.iter().map(String::as_str).collect();
    write(
        &opportunity_dir_in(dir.path()).join("2026-11-19.jsonl"),
        &lines,
    );
    let report = fold_status(dir.path(), GroupBy::Subagent, 1, day("2026-11-19"));
    let groups: Vec<(&str, u64)> = report.days[0]
        .groups
        .iter()
        .map(|(name, g)| (name.as_str(), g.opportunity_rows))
        .collect();
    assert_eq!(
        groups,
        [
            ("main", 1),
            ("qa", 2),
            ("qa (Agent result)", 1),
            ("unknown", 2),
            ("unknown (Agent result)", 1),
        ]
    );
}

/// #10973: a day the cap cut carries the share it lost, in JSON and in text;
/// a whole day carries neither.
#[test]
fn a_cut_day_reports_the_share_it_dropped() {
    let dir = tempfile::tempdir().expect("tmp");
    fixture(dir.path());
    let whole = fold_status(dir.path(), GroupBy::Tool, 1, day("2026-11-19"));
    assert!(!render_text(&whole).contains("PARTIAL"));
    // Three stored rows and nine dropped ones: 75% is missing.
    std::fs::write(
        opportunity_dir_in(dir.path()).join("2026-11-19.dropped"),
        ".........",
    )
    .expect("w");
    let report = fold_status(dir.path(), GroupBy::Tool, 1, day("2026-11-19"));
    let json = serde_json::to_value(&report).expect("json");
    assert_eq!(json["days"][0]["stored_rows"], 3, "{json}");
    assert_eq!(json["days"][0]["dropped_share_pct"], 75.0, "{json}");
    let text = render_text(&report);
    assert!(text.contains("PARTIAL: 75.0%"), "{text}");
    assert!(
        text.contains(">=1300"),
        "seen tokens are a lower bound: {text}"
    );
}

/// #10973: a full drop counter stops counting, so its share is a minimum.
#[test]
fn a_full_drop_counter_reads_as_at_least() {
    use crate::core::savings_opportunity::OPPORTUNITY_DROP_COUNTER_CAP_BYTES;
    let dir = tempfile::tempdir().expect("tmp");
    fixture(dir.path());
    let len = usize::try_from(OPPORTUNITY_DROP_COUNTER_CAP_BYTES).expect("fits");
    std::fs::write(
        opportunity_dir_in(dir.path()).join("2026-11-19.dropped"),
        vec![b'.'; len],
    )
    .expect("w");
    let report = fold_status(dir.path(), GroupBy::Tool, 1, day("2026-11-19"));
    let json = serde_json::to_value(&report).expect("json");
    assert_eq!(json["days"][0]["dropped_rows_is_minimum"], true, "{json}");
    assert!(render_text(&report).contains("PARTIAL: at least "));
}

#[test]
fn render_labels_upper_bound_and_undercount() {
    let dir = tempfile::tempdir().expect("tmp");
    fixture(dir.path());
    std::fs::write(
        opportunity_dir_in(dir.path()).join("2026-11-19.dropped"),
        "...",
    )
    .expect("w");
    let text = render_text(&fold_status(
        dir.path(),
        GroupBy::Tool,
        2,
        day("2026-11-20"),
    ));
    assert!(text.contains("UPPER BOUND"), "{text}");
    assert!(
        text.contains("2 wrote compress rows / 2 in opportunity ledger"),
        "{text}"
    );
    assert!(text.contains("chained=2 compressed=1"), "{text}");
    assert!(text.contains("predate tool_type"), "{text}");
    // #13629: the drop marker names dry-run rows and sits on its own line.
    let marker = "  opportunity ledger: 3 dry-run rows dropped (day cap); \
                  savings totals are not affected";
    let lines: Vec<&str> = text.lines().collect();
    let at = lines
        .iter()
        .position(|l| *l == marker)
        .unwrap_or_else(|| panic!("marker line missing: {text}"));
    assert!(lines[at - 1].starts_with("2026-11-19  sessions:"), "{text}");
    assert!(!text.contains("UNDERCOUNTED"), "{text}");
}

#[test]
fn compress_rows_per_day_counts_only_compress_rows() {
    let dir = tempfile::tempdir().expect("tmp");
    fixture(dir.path());
    let series = compress_rows_per_day(dir.path(), day("2026-11-20"), 3).expect("read");
    assert_eq!(
        series,
        vec![
            ("2026-11-18".to_string(), 0),
            ("2026-11-19".to_string(), 2),
            ("2026-11-20".to_string(), 0)
        ]
    );
}
