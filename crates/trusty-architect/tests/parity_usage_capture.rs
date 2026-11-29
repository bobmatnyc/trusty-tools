//! #12030 P3c2 parity: `usage.py`'s `parse_reset` and `parse_usage_capture`
//! against `tests/fixtures/9801/reset.jsonl` and `capture.jsonl`, written by
//! the prototype's Python (`regen_9801.py`).
//!
//! What: every `reset` and `capture` case of `corpus_9801.json` is run and
//! compared with the golden; a golden `{"raises": ...}` requires a Rust
//! error. The corpus covers a DST gap and overlap in New York (both forms)
//! and a Lord Howe half-hour overlap. The one divergence
//! (`huge_integral_percent_refused`) is pinned against the prototype's
//! output in `rulings.jsonl`, and the Fail-Open tests pin an error where the
//! prototype raises.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use trusty_architect::poller::steps::usage::{
    UsageError, UtcTime, parse_reset, parse_usage_capture,
};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/9801")
        .join(name)
}

fn corpus() -> TestResult<Value> {
    Ok(serde_json::from_str(&fs::read_to_string(fixture(
        "corpus_9801.json",
    ))?)?)
}

/// `[name, result]` rows of a golden file.
fn golden(name: &str) -> TestResult<Vec<(String, Value)>> {
    let mut out = Vec::new();
    for line in fs::read_to_string(fixture(name))?.lines() {
        let v: Value = serde_json::from_str(line)?;
        out.push((v[0].as_str().unwrap_or_default().to_owned(), v[1].clone()));
    }
    Ok(out)
}

fn case(c: &Value) -> TestResult<(&str, &str, UtcTime)> {
    let s = |i: usize| {
        c[i].as_str()
            .ok_or("corpus row is not [name, text, captured]")
    };
    Ok((s(0)?, s(1)?, UtcTime::parse_iso(s(2)?)?))
}

/// `{"ok": value}` for a result, or the golden's `raises` side for an error.
fn side(got: Result<Value, UsageError>, want: &Value) -> Value {
    match got {
        Ok(v) => json!({ "ok": v }),
        Err(_) if want.get("raises").is_some() => want.clone(),
        Err(e) => json!({ "raises": e.to_string() }),
    }
}

fn run_reset(text: &str, at: UtcTime) -> Result<Value, UsageError> {
    Ok(json!(parse_reset(text, at)?.map(UtcTime::iso)))
}

fn run_capture(text: &str, at: UtcTime) -> Result<Value, UsageError> {
    Ok(json!(parse_usage_capture(text, at)?))
}

#[test]
fn parse_reset_matches_python_goldens() -> TestResult {
    let c = corpus()?;
    let cases = c["reset"].as_array().ok_or("no reset cases")?;
    let want = golden("reset.jsonl")?;
    assert_eq!(cases.len(), want.len());
    for (row, (name, golden)) in cases.iter().zip(&want) {
        let (cname, text, at) = case(row)?;
        assert_eq!(cname, name);
        assert_eq!(side(run_reset(text, at), golden), *golden, "{name}");
    }
    Ok(())
}

/// The golden is `sort_keys` JSON and serde_json maps compare by key, so
/// `weekly_models` key order is not compared (see `weekly_models_keys_sorted`).
#[test]
fn parse_usage_capture_matches_python_goldens() -> TestResult {
    let c = corpus()?;
    let cases = c["capture"].as_array().ok_or("no capture cases")?;
    let want = golden("capture.jsonl")?;
    assert_eq!(cases.len(), want.len());
    for (row, (name, golden)) in cases.iter().zip(&want) {
        let (cname, text, at) = case(row)?;
        assert_eq!(cname, name);
        assert_eq!(side(run_capture(text, at), golden), *golden, "{name}");
    }
    Ok(())
}

/// The DST goldens by name, so a corpus edit cannot drop them silently.
#[test]
fn reset_goldens_cover_dst_gap_and_overlap() -> TestResult {
    let want = golden("reset.jsonl")?;
    let get = |n: &str| {
        want.iter()
            .find(|(k, _)| k == n)
            .map(|(_, v)| v["ok"].clone())
    };
    // Gap: 02:30 on 2026-03-08 does not exist; fold=0 uses EST (-5).
    assert_eq!(get("gap_time_form"), Some(json!("2026-03-08T07:30:00Z")));
    assert_eq!(get("gap_date_form"), Some(json!("2026-03-08T07:30:00Z")));
    // Overlap: 01:30 on 2026-11-01 happens twice; the date form takes EDT.
    assert_eq!(
        get("overlap_date_form"),
        Some(json!("2026-11-01T05:30:00Z"))
    );
    // The time form keeps the capture's fold: second pass, EST.
    assert_eq!(
        get("overlap_time_first_pass"),
        Some(json!("2026-11-01T05:45:00Z"))
    );
    assert_eq!(
        get("overlap_time_second_pass"),
        Some(json!("2026-11-01T06:45:00Z"))
    );
    assert_eq!(
        get("overlap_lord_howe_second_pass"),
        Some(json!("2026-04-04T15:20:00Z"))
    );
    Ok(())
}

/// Fail-Open: a phrase the prototype raises on is an error, never a UTC
/// guess or a `None` reset.
#[test]
fn parse_reset_fails_closed() -> TestResult {
    let at = UtcTime::parse_iso("2026-10-07T16:12:00Z")?;
    let err = parse_reset("Resets 4pm (Mars/Olympus)", at);
    assert!(matches!(err, Err(UsageError::UnknownZone(ref k)) if k == "Mars/Olympus"));
    let err = parse_reset("Resets Foo 9 at 3am", at);
    assert!(matches!(err, Err(UsageError::UnknownMonth(ref m)) if m == "foo"));
    assert_eq!(
        UsageError::UnknownMonth("foo".into()).to_string(),
        "KeyError: 'foo'"
    );
    assert!(matches!(
        parse_reset("Resets Feb 29 at 3am", at),
        Err(UsageError::BadDate(_))
    ));
    assert!(matches!(
        parse_reset("Resets 3:99pm", at),
        Err(UsageError::BadDate(_))
    ));
    Ok(())
}

/// Fail-Open: a bad `Resets` line or percent stops the whole capture; no
/// partial reading with a dropped reset comes back.
#[test]
fn parse_usage_capture_fails_closed() -> TestResult {
    let at = UtcTime::parse_iso("2026-10-07T16:12:00Z")?;
    let bad_reset = "Current session\n9% used\nResets Foo 9 at 3am";
    assert!(matches!(
        parse_usage_capture(bad_reset, at),
        Err(UsageError::UnknownMonth(_))
    ));
    let inf = format!("Current week\n{}% used", "9".repeat(400));
    assert!(matches!(
        parse_usage_capture(&inf, at),
        Err(UsageError::BadPercent(_))
    ));
    Ok(())
}

/// Ruling `huge_integral_percent_refused`: Python keeps an integral percent
/// past `i64` as a big int; the ledger's percent cannot hold it, so the port
/// refuses the capture rather than round or clamp it.
#[test]
fn huge_integral_percent_is_refused() -> TestResult {
    let rulings = fs::read_to_string(fixture("rulings.jsonl"))?;
    let row: Value = rulings
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .find(|r| r["ruling"] == "huge_integral_percent_refused")
        .ok_or("no huge_integral_percent_refused row")?;
    // The prototype's big int is past u64, so serde_json reads it as a float.
    let proto = row["prototype"]["ok"]["pct5h"].as_f64().ok_or("no pct5h")?;
    assert!(proto > 9.2e18);
    let text = corpus()?["huge_percent"]
        .as_str()
        .ok_or("no huge_percent")?
        .to_owned();
    let at = UtcTime::parse_iso("2026-10-07T16:12:00Z")?;
    assert!(matches!(
        parse_usage_capture(&text, at),
        Err(UsageError::BadPercent(_))
    ));
    // The largest integral float below 2^63 is still an int.
    let edge = "Current session\n9223372036854774784% used";
    let got = parse_usage_capture(edge, at)?.ok_or("no reading")?;
    assert_eq!(got.pct5h, json!(9_223_372_036_854_774_784_i64));
    Ok(())
}
