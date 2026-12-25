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
    let json = serde_json::to_value(bash).expect("json");
    assert_eq!(json["compress_rows"], 1);
    assert_eq!(json["tokens_compressed"], 1_000);
    assert_eq!(json["tokens_saved"], 750);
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
    let old = serde_json::to_value(&report.days[1].groups[UNATTRIBUTED]).expect("json");
    assert_eq!(old["compress_rows"], 1);
    assert_eq!(old["tokens_saved"], 40);
    assert_eq!(old["tokens_compressed"], 0);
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

/// Write `opportunity` rows and `ledger` rows for 2026-11-19.
fn seed_day(root: &Path, opportunity: &[String], ledger: &[&str]) {
    let rows: Vec<&str> = opportunity.iter().map(String::as_str).collect();
    write(&opportunity_dir_in(root).join("2026-11-19.jsonl"), &rows);
    write(&savings_log_in(root), ledger);
}

/// One 400-byte read by `agent` on 2026-11-19.
fn read_by(agent: &str) -> String {
    let ts = "2026-11-19T01:00:00Z";
    opp(ts, "s1", "PostToolUse", "read", "Read", 400, 400, "no_gain")
        .replace('}', &format!(r#","agent":"{agent}"}}"#))
}

/// #10973: here no ledger row names a subagent, so a named group's savings are
/// unknown, never 0. `unknown` holds the whole figure, is there even when every
/// row has a name, and the text says that it cannot be assigned.
#[test]
fn savings_no_row_assigns_to_a_subagent_are_unknown_not_zero() {
    let dir = tempfile::tempdir().expect("tmp");
    seed_day(
        dir.path(),
        &[read_by("qa"), read_by("main")],
        &[
            r#"{"ts":"2026-11-19T01:00:00Z","session_id":"s1","technique":"compress","tokens_saved":750,"tokens_before":1000,"tool_type":"bash"}"#,
        ],
    );
    let report = fold_status(dir.path(), GroupBy::Subagent, 2, day("2026-11-19"));
    let json = serde_json::to_value(&report).expect("json");
    let groups = &json["days"][0]["groups"];
    for name in ["qa", "main"] {
        for field in ["compress_rows", "tokens_compressed", "tokens_saved"] {
            let figure = groups[name].get(field).expect("the key stays");
            assert!(figure.is_null(), "{name}.{field}: {json}");
        }
    }
    assert_eq!(groups["unknown"]["tokens_saved"], 750, "{json}");
    let empty_day = &json["days"][1]["groups"]["unknown"];
    assert_eq!(empty_day["tokens_saved"], 0, "always there: {json}");
    let text = render_text(&report);
    let line = |name: &str| {
        text.lines()
            .find(|l| l.split_whitespace().next() == Some(name))
            .unwrap_or_else(|| panic!("no {name} line: {text}"))
            .split_whitespace()
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    assert_eq!(line("qa")[1..5], ["100", "unknown", "unknown", "unknown"]);
    assert_eq!(line("unknown")[1..4], ["0", "1000", "750"]);
    assert!(text.contains("cannot be assigned to a subagent"), "{text}");
}

/// #10973: a ledger row that does name its subagent counts under that name, and
/// there a saving of 0 is a measured 0.
#[test]
fn a_ledger_row_that_names_its_subagent_shows_a_real_zero() {
    let dir = tempfile::tempdir().expect("tmp");
    seed_day(
        dir.path(),
        &[read_by("qa"), read_by("main")],
        &[
            r#"{"ts":"2026-11-19T01:00:00Z","session_id":"s1","technique":"compress","tokens_saved":0,"tokens_before":60,"tool_type":"bash","agent":"qa"}"#,
        ],
    );
    let report = fold_status(dir.path(), GroupBy::Subagent, 1, day("2026-11-19"));
    let json = serde_json::to_value(&report).expect("json");
    let groups = &json["days"][0]["groups"];
    assert_eq!(groups["qa"]["compress_rows"], 1, "{json}");
    assert_eq!(groups["qa"]["tokens_saved"], 0, "{json}");
    assert!(groups["main"]["tokens_saved"].is_null(), "{json}");
    assert_eq!(groups["unknown"]["tokens_saved"], 0, "{json}");
}

/// #10973: one dispatch writes an `Agent` row and a `SubagentStop` row for the
/// same response; the `subagent` tool group counts it once.
#[test]
fn by_tool_a_subagent_response_counts_once() {
    let dir = tempfile::tempdir().expect("tmp");
    let ts = "2026-11-19T01:00:00Z";
    let row = |event, tool| opp(ts, "s1", event, "subagent", tool, 400, 400, "no_gain");
    seed_day(
        dir.path(),
        &[
            row("SubagentStop", "SubagentStop"),
            row("PostToolUse", "Agent"),
            row("PostToolUse", "Task"),
        ],
        &[],
    );
    let report = fold_status(dir.path(), GroupBy::Tool, 1, day("2026-11-19"));
    let groups: Vec<(&str, u64, u64)> = report.days[0]
        .groups
        .iter()
        .map(|(name, g)| (name.as_str(), g.opportunity_rows, g.tokens_seen))
        .collect();
    assert_eq!(
        groups,
        [("subagent", 1, 100), ("subagent (Agent result)", 2, 200)]
    );
    assert!(render_text(&report).contains("overlaps"));
}

/// #10973: the ledger counts text before compression and the hook sees it
/// after, so compressed can exceed seen; that is no share, never one over 100%.
#[test]
fn a_share_above_100_percent_is_unknown() {
    let dir = tempfile::tempdir().expect("tmp");
    let ts = "2026-11-19T01:00:00Z";
    seed_day(
        dir.path(),
        &[
            opp(
                ts,
                "s1",
                "PostToolUse",
                "bash",
                "ls",
                400,
                400,
                "compressed",
            ),
            opp(ts, "s1", "PostToolUse", "read", "Read", 400, 400, "no_gain"),
        ],
        &[
            r#"{"ts":"2026-11-19T01:00:00Z","session_id":"s1","technique":"compress","tokens_saved":900,"tokens_before":1000,"tool_type":"bash"}"#,
        ],
    );
    for (by, name) in [(GroupBy::Tool, "bash"), (GroupBy::Subagent, "unknown")] {
        let report = fold_status(dir.path(), by, 1, day("2026-11-19"));
        let share = report.days[0].groups[name].share_compressed_pct;
        assert_eq!(share, None, "{name}");
        assert!(!render_text(&report).contains("500.0%"));
    }
    let report = fold_status(dir.path(), GroupBy::Tool, 1, day("2026-11-19"));
    let read = &report.days[0].groups["read"];
    assert_eq!(read.share_compressed_pct, Some(0.0), "a measured 0 stays");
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

/// #11034 (AC3, AC4): old rows report exactly as before; an unpriced row adds
/// its tokens and is counted, and every key a present reader uses stays.
#[test]
fn an_unpriced_row_adds_its_tokens_and_is_counted_apart() {
    let dir = tempfile::tempdir().expect("tmp");
    fixture(dir.path());
    let render = || {
        render_text(&fold_status(
            dir.path(),
            GroupBy::Tool,
            2,
            day("2026-11-20"),
        ))
    };
    assert!(!render().contains("cost unknown"), "{}", render());

    let ledger = savings_log_in(dir.path());
    let mut text = std::fs::read_to_string(&ledger).expect("read");
    text.push_str("\n{\"ts\":\"2026-11-19T09:00:00Z\",\"session_id\":\"s1\",\"technique\":\"compress\",\"tokens_saved\":50,\"tokens_before\":60,\"cost_saved_usd\":0.0,\"basis\":\"x\",\"model_source\":\"statusline\",\"surface\":\"tm\",\"cost_unknown\":true,\"tool_type\":\"bash\",\"tool_name\":\"cargo\"}\n");
    std::fs::write(&ledger, text).expect("write");

    let report = fold_status(dir.path(), GroupBy::Tool, 2, day("2026-11-20"));
    let json = serde_json::to_value(&report).expect("json");
    let d = &json["days"][1];
    assert_eq!(d["cost_unknown_rows"], 1, "{json}");
    assert_eq!(json["days"][0]["cost_unknown_rows"], 0, "{json}");
    assert_eq!(d["groups"]["bash"]["tokens_saved"], 800, "{json}");
    assert_eq!(d["groups"]["bash"]["compress_rows"], 2, "{json}");
    let shown = render();
    assert!(shown.contains("cost unknown for 1 compress row"), "{shown}");
}

/// #11034: a day that holds nothing but rows with an unknown cost names their
/// count, by either grouping, and keeps their tokens; it is no empty day.
#[test]
fn a_day_of_only_unknown_costs_still_names_their_count() {
    let dir = tempfile::tempdir().expect("tmp");
    let row = r#"{"ts":"2026-11-19T09:00:00Z","session_id":"s1","technique":"compress","tokens_saved":50,"tokens_before":60,"cost_saved_usd":0.0,"basis":"x","model_source":"statusline","surface":"tm","cost_unknown":true,"tool_type":"bash","tool_name":"cargo","agent":"qa"}"#;
    write(&savings_log_in(dir.path()), &[row, row]);
    for (by, group) in [(GroupBy::Tool, "bash"), (GroupBy::Subagent, "qa")] {
        let report = fold_status(dir.path(), by, 1, day("2026-11-19"));
        assert_eq!(report.days[0].cost_unknown_rows, 2, "{group}");
        let saved = report.days[0].groups[group].tokens_saved;
        assert_eq!(saved, Some(100), "{group}");
        let text = render_text(&report);
        assert!(text.contains("cost unknown for 2 compress rows"), "{text}");
        assert!(!text.contains("(no rows)"), "{text}");
    }
}

/// #11038: rows that do not say what they saved are counted, by either
/// grouping, so their day is no plain 0; a stated 0 is not one of them.
#[test]
fn rows_with_unknown_savings_are_counted_and_named() {
    let dir = tempfile::tempdir().expect("tmp");
    let row = |day: u32, saved: &str| {
        format!(
            r#"{{"ts":"2026-11-{day}T09:00:00Z","session_id":"s1","technique":"compress","tokens_before":60{saved},"tool_type":"bash","agent":"qa"}}"#
        )
    };
    let absent = row(19, "");
    let null = row(19, r#","tokens_saved":null"#);
    let zero = row(20, r#","tokens_saved":0"#);
    write(&savings_log_in(dir.path()), &[&absent, &null, &zero]);
    for by in [GroupBy::Tool, GroupBy::Subagent] {
        let report = fold_status(dir.path(), by, 2, day("2026-11-20"));
        let json = serde_json::to_value(&report).expect("json");
        assert_eq!(json["days"][0]["unknown_saved_rows"], 0, "{json}");
        assert_eq!(json["days"][1]["unknown_saved_rows"], 2, "{json}");
        let text = render_text(&report);
        assert!(
            text.contains("saved tokens unknown for 2 compress rows"),
            "{text}"
        );
        assert_eq!(text.matches("saved tokens unknown").count(), 1, "{text}");
    }
}
