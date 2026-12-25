//! Tests for the savings trend aggregate (#11038).

use super::*;
use std::io::Write;
use std::path::PathBuf;

use serde_json::json;

use crate::core::savings::savings_log_in;
use crate::core::savings_opportunity::opportunity_dir_in;
use crate::core::savings_status::{GroupBy, fold_status};
use crate::core::savings_status_window::window_totals;

fn today() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 11, 20).expect("date")
}

/// A `compress` row; `rest` is more JSON fields, with their leading comma.
fn row(ts: &str, before: u64, rest: &str) -> String {
    format!(
        r#"{{"ts":"{ts}","session_id":"s1","technique":"compress","cost_saved_usd":0.0,"basis":"b","tokens_before":{before}{rest}}}"#
    )
}

fn append(root: &Path, lines: &[String]) -> PathBuf {
    let path = savings_log_in(root);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .expect("open");
    for line in lines {
        writeln!(file, "{line}").expect("append");
    }
    path
}

/// The trend as the JSON a view gets, and what the refresh read.
fn refreshed(cache: &SavingsTrendCache, root: &Path) -> (Value, Refresh) {
    let (trend, refresh) = cache.trend(root, 14, today());
    (serde_json::to_value(trend).expect("JSON"), refresh)
}

fn trend(cache: &SavingsTrendCache, root: &Path) -> Value {
    refreshed(cache, root).0
}

/// AC1: rows, tokens in and tokens saved equal `tm savings status --days 14`,
/// for the window and for each day.
fn assert_equals_the_cli(trend: &Value, root: &Path) {
    let report = fold_status(root, GroupBy::Tool, 14, today());
    let sum = |groups: &std::collections::BTreeMap<_, crate::core::savings_status::GroupStats>| {
        groups.values().fold([0; 3], |t, g| {
            [
                t[0] + g.compress_rows.unwrap_or(0),
                t[1] + g.tokens_compressed.unwrap_or(0),
                t[2] + g.tokens_saved.unwrap_or(0),
            ]
        })
    };
    let ours = |surfaces: &Value| {
        let surfaces = surfaces.as_object().expect("surfaces");
        surfaces.values().fold([0; 3], |t, s| {
            [
                t[0] + s["compress_rows"].as_u64().expect("rows"),
                t[1] + s["tokens_compressed"].as_u64().expect("tokens"),
                t[2] + s["tokens_saved"].as_u64().unwrap_or(0),
            ]
        })
    };
    assert_eq!(
        ours(&trend["totals"]),
        sum(&window_totals(&report).groups),
        "{trend}"
    );
    let days = trend["days"].as_array().expect("days");
    assert_eq!(days.len(), 14);
    for (ours_day, cli_day) in days.iter().zip(report.days.iter().rev()) {
        assert_eq!(ours_day["day"], cli_day.day);
        assert_eq!(ours(&ours_day["surfaces"]), sum(&cli_day.groups));
    }
}

fn fixture() -> Vec<String> {
    vec![
        row("2026-11-19T01:00:00Z", 1000, r#","tokens_saved":750"#),
        row("2026-11-19T02:00:00Z", 500, r#","tokens_saved":0"#),
        row("2026-11-07T00:00:00Z", 100, r#","tokens_saved":40"#),
        row("2026-11-06T23:59:59Z", 9, r#","tokens_saved":5"#),
        "{torn".to_string(),
        r#"{"ts":"2026-11-19T03:00:00Z","session_id":"s1","technique":"divert","tokens_saved":7,"tokens_before":8}"#.to_string(),
    ]
}

#[test]
fn the_trend_equals_the_cli_totals_and_reads_only_new_rows() {
    let dir = tempfile::tempdir().expect("tmp");
    let root = dir.path();
    let path = append(root, &fixture());
    let cache = SavingsTrendCache::default();
    let first = trend(&cache, root);
    assert_eq!(
        first["totals"]["tm"],
        json!({"compress_rows": 3, "tokens_compressed": 1600, "tokens_saved": 790, "unknown_saved_rows": 0})
    );
    assert_eq!(first["days"][0]["day"], "2026-11-07", "oldest day first");
    assert_equals_the_cli(&first, root);
    assert_eq!(refreshed(&cache, root).1, Refresh::default());

    let new = row("2026-11-20T01:00:00Z", 10, r#","tokens_saved":4"#);
    append(root, std::slice::from_ref(&new));
    let size = std::fs::metadata(&path).expect("meta").len();
    let (second, refresh) = refreshed(&cache, root);
    assert!(!refresh.rebuilt);
    // The small file is its own check window: twice the old bytes at most.
    assert!(refresh.bytes_read <= size, "{refresh:?}");
    assert_eq!(second["totals"]["tm"]["compress_rows"], 4);
    assert_equals_the_cli(&second, root);
}

/// The repair removes rows and writes a new file: rebuilt, never added on top.
#[test]
fn the_trend_equals_the_cli_after_a_repair() {
    let dir = tempfile::tempdir().expect("tmp");
    let root = dir.path();
    let path = append(root, &fixture());
    let cache = SavingsTrendCache::default();
    trend(&cache, root);

    let planned = crate::core::savings_repair::plan(&path).expect("plan");
    crate::core::savings_repair::apply(&path, &planned, chrono::Utc::now()).expect("apply");
    let text = std::fs::read_to_string(&path).expect("ledger");
    assert!(!text.contains("{torn"), "the repair changed the file");

    let (after, refresh) = refreshed(&cache, root);
    assert!(refresh.rebuilt, "{refresh:?}");
    assert_equals_the_cli(&after, root);
}

/// Unknown savings are null plus a count, never 0; a day with some known rows
/// shows their sum and still counts the unknown ones.
#[test]
fn unknown_savings_are_null_with_a_count() {
    let dir = tempfile::tempdir().expect("tmp");
    let root = dir.path();
    append(
        root,
        &[
            row("2026-11-18T01:00:00Z", 100, ""),
            row("2026-11-19T01:00:00Z", 100, r#","tokens_saved":null"#),
            row("2026-11-19T02:00:00Z", 50, r#","tokens_saved":30"#),
        ],
    );
    let trend = trend(&SavingsTrendCache::default(), root);
    let day = |i: usize| trend["days"][i]["surfaces"]["tm"].clone();
    assert_eq!(
        day(11),
        json!({"compress_rows": 1, "tokens_compressed": 100, "tokens_saved": null, "unknown_saved_rows": 1})
    );
    assert_eq!(day(12)["tokens_saved"], 30);
    assert_eq!(day(12)["unknown_saved_rows"], 1);
    assert_eq!(day(13)["tokens_saved"], 0, "no rows is a real zero");
    assert_eq!(trend["totals"]["tm"]["unknown_saved_rows"], 2);
    assert_equals_the_cli(&trend, root);
}

/// AC1 on #11034's rows: a named caller and an unknown cost change no figure,
/// by either grouping of the CLI, and both sides count the same unknown rows.
#[test]
fn named_and_unpriced_rows_agree_with_the_cli_by_either_grouping() {
    let dir = tempfile::tempdir().expect("tmp");
    let root = dir.path();
    let ts = "2026-11-19T01:00:00Z";
    append(
        root,
        &[
            row(ts, 10, r#","tokens_saved":5"#),
            row(
                ts,
                100,
                r#","tokens_saved":60,"surface":"tm","agent":"qa","cost_unknown":true"#,
            ),
            row(
                ts,
                40,
                r#","tokens_saved":null,"surface":"tm","agent":"main""#,
            ),
        ],
    );
    let trend = trend(&SavingsTrendCache::default(), root);
    let ours = &trend["days"][12]["surfaces"]["tm"];
    assert_eq!(
        *ours,
        json!({"compress_rows": 3, "tokens_compressed": 150, "tokens_saved": 65, "unknown_saved_rows": 1})
    );
    for by in [GroupBy::Tool, GroupBy::Subagent] {
        let report = fold_status(root, by, 14, today());
        let cli = serde_json::to_value(&report.days[1]).expect("JSON");
        let groups = cli["groups"].as_object().expect("groups");
        for key in ["compress_rows", "tokens_compressed", "tokens_saved"] {
            let sum: u64 = groups.values().filter_map(|g| g[key].as_u64()).sum();
            assert_eq!(ours[key], sum, "{key}: {cli}");
        }
        assert_eq!(cli["cost_unknown_rows"], 1, "{cli}");
        assert_eq!(
            cli["unknown_saved_rows"], ours["unknown_saved_rows"],
            "{cli}"
        );
    }
}

/// Works before and after #11034: no `surface` is tm, a known price gap keeps
/// its tokens, and a surface that is not a short plain name is not repeated.
#[test]
fn rows_group_by_surface_and_a_row_without_one_is_tm() {
    let dir = tempfile::tempdir().expect("tmp");
    let root = dir.path();
    let saved = |more: &str| format!(r#","tokens_saved":5{more}"#);
    append(
        root,
        &[
            row("2026-11-19T01:00:00Z", 10, &saved("")),
            row(
                "2026-11-19T01:00:00Z",
                10,
                &saved(r#","surface":"tm","agent":"qa","cost_unknown":true"#),
            ),
            row("2026-11-19T01:00:00Z", 10, &saved(r#","surface":"tcode""#)),
            row(
                "2026-11-19T01:00:00Z",
                10,
                &saved(r#","surface":"/Users/x/secret.txt""#),
            ),
        ],
    );
    let trend = trend(&SavingsTrendCache::default(), root);
    let totals = &trend["totals"];
    assert_eq!(totals["tm"]["compress_rows"], 2, "{totals}");
    assert_eq!(totals["tcode"]["tokens_saved"], 5, "{totals}");
    assert_eq!(totals["other"]["compress_rows"], 1, "{totals}");
    assert!(!trend.to_string().contains("secret"), "{trend}");
    assert_eq!(
        trend["days"][0]["surfaces"]["tcode"]["compress_rows"], 0,
        "every day carries every surface of the window"
    );
    assert_equals_the_cli(&trend, root);
}

/// A missing ledger is a real zero. An unreadable one has no figures and says
/// so without its path.
#[test]
fn an_unreadable_ledger_is_not_a_zero() {
    let dir = tempfile::tempdir().expect("tmp");
    let root = dir.path();
    let cache = SavingsTrendCache::default();
    let empty = trend(&cache, root);
    assert_eq!(empty["totals"]["tm"]["tokens_saved"], 0);
    assert!(empty.get("read_errors").is_none(), "{empty}");

    std::fs::create_dir_all(savings_log_in(root)).expect("a directory in its place");
    let unreadable = trend(&cache, root);
    assert_eq!(unreadable["totals"], json!({}));
    assert_eq!(unreadable["days"][0]["surfaces"], json!({}));
    assert_eq!(unreadable["read_errors"].as_array().map(Vec::len), Some(1));
    let path = root.to_string_lossy().into_owned();
    assert!(!unreadable.to_string().contains(&path), "{unreadable}");
}

/// "Off" comes from the hook's own newest rows, as in `tm doctor`, and a cut
/// day is marked.
#[test]
fn the_rewrite_state_and_the_partial_day_come_from_the_hook_rows() {
    let dir = tempfile::tempdir().expect("tmp");
    let root = dir.path();
    let opportunity = opportunity_dir_in(root);
    std::fs::create_dir_all(&opportunity).expect("mkdir");
    let file = opportunity.join("2026-11-19.jsonl");
    let bash = |reason: &str| {
        format!(
            r#"{{"ts":"2026-11-19T01:00:00Z","session_id":"s1","event":"PostToolUse","tool_type":"bash","tool_name":"ls","bytes_returned":400,"bytes_scanned":400,"would_compress_bytes":100,"skip_reason":"{reason}"}}"#
        )
    };
    let cache = SavingsTrendCache::default();
    let state = || trend(&cache, root)["rewrite"].clone();
    assert_eq!(state(), json!({"state": "unknown"}));

    std::fs::write(&file, format!("{}\n", bash("rewrite_off"))).expect("write");
    assert_eq!(state(), json!({"state": "off", "as_of": "2026-11-19"}));

    let mut open = std::fs::OpenOptions::new()
        .append(true)
        .open(&file)
        .expect("open");
    writeln!(open, "{}", bash("compressed")).expect("append");
    assert_eq!(state(), json!({"state": "on", "as_of": "2026-11-19"}));

    std::fs::write(opportunity.join("2026-11-19.dropped"), ".").expect("marker");
    let days = trend(&cache, root)["days"].clone();
    assert_eq!(days[12]["opportunity_partial"], true, "{days}");
    assert_eq!(days[13]["opportunity_partial"], false, "{days}");
}

#[test]
fn days_outside_1_to_14_are_refused() {
    assert_eq!(trend_days(None), Ok(14));
    assert_eq!(trend_days(Some(&json!(1))), Ok(1));
    for bad in [json!(0), json!(15), json!(-1), json!(1.5), json!("7")] {
        let error = trend_days(Some(&bad)).expect_err("out of range");
        assert!(error.contains("1 to 14"), "{error}");
    }
}

/// Two callers at once get the same whole figures.
#[test]
fn parallel_readers_get_the_same_figures() {
    let dir = tempfile::tempdir().expect("tmp");
    let root = dir.path();
    append(root, &fixture());
    let cache = SavingsTrendCache::default();
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..4)
            .map(|_| scope.spawn(|| trend(&cache, root)["totals"]["tm"]["compress_rows"].clone()))
            .collect();
        for handle in handles {
            assert_eq!(handle.join().expect("reader"), 3);
        }
    });
}
