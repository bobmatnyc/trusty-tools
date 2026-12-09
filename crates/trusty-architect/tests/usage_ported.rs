//! #9801 slice 1: the prototype's `scripts/test_usage.py`, ported by name.
//!
//! Each `// Python: <name>` test is the prototype test of that name, run
//! against the Rust port with the prototype's own inputs. The list it is held
//! to, and the tests left out with the reason, are in
//! `tests/fixtures/9801/python_tests_9801.txt`.

use std::fs;
use std::path::Path;

use serde_json::{Map, Value, json};
use trusty_architect::classify::{DETAIL_MAX, alert};
use trusty_architect::poller::steps::usage::{
    CacheData, Outcome, Pct, ProbeLauncher, Reading, RecordingProbe, UsageError, UsagePaths,
    UtcTime, Window, append_ledger, burn_rate, cli, effective, format_plan, format_summary,
    in_text, invalidate_row, parse_reset, parse_usage_capture, plan, poll_step, project,
    read_ledger, record_outcome, refusal_text, rows_from_values, runway, sample_cache,
    usage_alerts, usage_step,
};
use trusty_architect::{Clock, SystemClock};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

const GM: &str = "a2@example.com";
const A3: &str = "a3@example.com";
const ACME: &str = "a5@example.com";

fn t(s: &str) -> TestResult<UtcTime> {
    Ok(UtcTime::parse_iso(s)?)
}

fn row(ts: &str, acct: &str, p5: Value, r5: Value, pw: Value, rw: Value) -> Value {
    json!({"ts": ts, "account": acct, "pct5h": p5, "reset5h": r5, "pctwk": pw, "resetwk": rw,
           "weekly_models": {}, "source": "manual"})
}

/// test_usage.py's `fleet()`: the 16:1xZ readings of 2026-10-07 plus a3's 13:09Z.
fn fleet(extra: Vec<Value>) -> Vec<Value> {
    let mut rows = vec![
        row(
            "2026-10-07T13:09:00Z",
            A3,
            json!(3),
            json!("2026-10-07T17:59:00Z"),
            json!(1),
            json!("2026-10-13T10:59:00Z"),
        ),
        row(
            "2026-10-07T16:15:00Z",
            A3,
            json!(100),
            json!("2026-10-07T18:00:00Z"),
            json!(27),
            json!("2026-10-13T11:00:00Z"),
        ),
        row(
            "2026-10-07T16:12:00Z",
            GM,
            json!(9),
            json!("2026-10-07T20:50:00Z"),
            json!(84),
            json!("2026-10-09T07:00:00Z"),
        ),
        row(
            "2026-10-07T16:17:00Z",
            "a4@example.com",
            json!(0),
            Value::Null,
            json!(89),
            json!("2026-10-12T15:00:00Z"),
        ),
        row(
            "2026-10-07T16:17:00Z",
            "a1@example.com",
            json!(0),
            Value::Null,
            json!(93),
            json!("2026-10-10T15:00:00Z"),
        ),
        row(
            "2026-10-07T16:16:00Z",
            "a6@example.com",
            json!(0),
            Value::Null,
            json!(96),
            json!("2026-10-11T09:00:00Z"),
        ),
        row(
            "2026-10-07T16:18:00Z",
            ACME,
            json!(0),
            Value::Null,
            json!(50),
            json!("2026-10-12T11:00:00Z"),
        ),
    ];
    rows.extend(extra);
    rows
}

fn rows(values: Vec<Value>) -> TestResult<Vec<Reading>> {
    Ok(rows_from_values(values)?)
}

fn gm_6030() -> Value {
    row(
        "2026-10-07T14:30:00Z",
        GM,
        json!(1),
        json!("2026-10-07T20:50:00Z"),
        json!(60),
        json!("2026-10-09T07:00:00Z"),
    )
}

// Python: test_projection_math_carol_pair
#[test]
fn test_projection_math_carol_pair() -> TestResult {
    let pair: Vec<Value> = fleet(vec![])
        .into_iter()
        .filter(|r| r["account"] == A3)
        .collect();
    let p = project(&rows(pair)?, A3, t("2026-10-07T16:20:00Z")?, Window::Week)?
        .ok_or("no projection")?;
    // 1% at 13:09 -> 27% at 16:15 = 26 points in 3.1 h; 73 left at that rate
    let want = 26.0 / (186.0 / 60.0);
    assert!((p.rate - want).abs() <= want * 1e-6, "{}", p.rate);
    assert_eq!(p.at, t("2026-10-07T16:15:00Z")?.plus_hours(73.0 / p.rate)?);
    assert!(p.before_reset);
    assert_eq!(p.pct, 27.0);
    Ok(())
}

// Python: test_no_rate_from_one_sample_or_falling_or_gap
#[test]
fn test_no_rate_from_one_sample_or_falling_or_gap() -> TestResult {
    let now = t("2026-10-08T00:00:00Z")?;
    let one = row(
        "2026-10-07T16:12:00Z",
        "a",
        json!(9),
        Value::Null,
        json!(84),
        json!("2026-10-09T07:00:00Z"),
    );
    assert!(burn_rate(&rows(vec![one.clone()])?, "a", now, Window::Week)?.is_none());
    let far = row(
        "2026-10-07T23:50:00Z",
        "a",
        json!(9),
        Value::Null,
        json!(90),
        json!("2026-10-09T07:00:00Z"),
    ); // 7.6 h gap, 6 points: a reliable span, so the gap no longer blocks the rate (653462c481)
    let rate = burn_rate(&rows(vec![one.clone(), far])?, "a", now, Window::Week)?
        .ok_or("no rate")?
        .rate;
    assert!((rate - 6.0 / (458.0 / 60.0)).abs() < 1e-9, "{rate}");
    let short_gap = row(
        "2026-10-07T16:40:00Z",
        "a",
        json!(9),
        Value::Null,
        json!(85),
        json!("2026-10-09T07:00:00Z"),
    ); // 28 min, 1 point: noise
    assert!(burn_rate(&rows(vec![one.clone(), short_gap])?, "a", now, Window::Week)?.is_none());
    let other = row(
        "2026-10-07T16:40:00Z",
        "a",
        json!(9),
        Value::Null,
        json!(90),
        json!("2026-10-16T07:00:00Z"),
    );
    assert!(burn_rate(&rows(vec![one, other])?, "a", now, Window::Week)?.is_none());
    Ok(())
}

// Python: test_reset_passed_counts_as_zero_and_is_flagged_inferred
#[test]
fn test_reset_passed_counts_as_zero_and_is_flagged_inferred() -> TestResult {
    let rec = rows(vec![row(
        "2026-10-06T18:58:00Z",
        "d",
        json!(91),
        json!("2026-10-06T21:00:00Z"),
        json!(25),
        json!("2026-10-12T11:00:00Z"),
    )])?;
    let e = effective(&rec[0], t("2026-10-07T16:00:00Z")?)?;
    assert_eq!(
        (e.pct5h, e.inferred5h, e.pctwk, e.inferredwk),
        (Some(Pct::Int(0)), true, Some(Pct::Int(25)), false)
    );
    let e2 = effective(&rec[0], t("2026-10-12T12:00:00Z")?)?;
    assert_eq!((e2.pctwk, e2.inferredwk), (Some(Pct::Int(0)), true));
    let started = rows(vec![row(
        "2026-10-07T16:17:00Z",
        "r",
        json!(0),
        Value::Null,
        json!(89),
        json!("2026-10-12T15:00:00Z"),
    )])?;
    let started = effective(&started[0], t("2026-10-07T16:30:00Z")?)?;
    // window not started: 0, not inferred
    assert_eq!(started.pct5h, Some(Pct::Int(0)));
    assert!(!started.inferred5h);
    Ok(())
}

// Python: test_plan_names_best_next_account_and_ignores_5h
#[test]
fn test_plan_names_best_next_account_and_ignores_5h() -> TestResult {
    let now = t("2026-10-07T16:20:00Z")?;
    let p = plan(&rows(fleet(vec![gm_6030()]))?, now, Some(GM))?; // 60% -> 84% in 1.7 h
    assert!(p.need);
    // Lowest weekly (27%); its 100% 5h window no longer excludes it (fad85e6a7a).
    assert_eq!(p.next.as_ref().map(|(a, _)| a.as_str()), Some(A3));
    assert!(!p.skipped.iter().any(|(_, why)| why.contains("5h")));
    let alts: Vec<&str> = p.alternatives.iter().map(|(a, _)| a.as_str()).collect();
    // 93/96 tie within 5 points: later reset first
    assert_eq!(
        alts,
        [ACME, "a4@example.com", "a6@example.com", "a1@example.com"]
    );
    // #12030 P3c1: format_plan is ported.
    let text = format_plan(&p)?;
    assert!(text.contains(&format!("Next account: {A3}")) && text.contains("Cut over within"));
    Ok(())
}

// Python: test_plan_no_cutover_when_healthy_and_limit_reached_means_now
#[test]
fn test_plan_no_cutover_when_healthy_and_limit_reached_means_now() -> TestResult {
    let now = t("2026-10-07T16:20:00Z")?;
    let healthy: Vec<Value> = fleet(vec![])
        .into_iter()
        .filter(|r| r["account"] != GM)
        .collect();
    assert!(!plan(&rows(healthy)?, now, Some(ACME))?.need);
    // 5h at 100% is not a trigger (fad85e6a7a).
    let p = plan(&rows(fleet(vec![]))?, now, Some(A3))?;
    assert!(!p.triggers.iter().any(|(_, why)| why.contains("5-hour")));
    let full = fleet(vec![row(
        "2026-10-07T16:18:00Z",
        GM,
        json!(1),
        json!("2026-10-07T20:50:00Z"),
        json!(100),
        json!("2026-10-09T07:00:00Z"),
    )]);
    let p = plan(&rows(full)?, now, Some(GM))?;
    assert!(p.need);
    assert_eq!(p.switch_at, Some(now));
    assert!(
        p.triggers[0].1.contains("weekly limit reached"),
        "{:?}",
        p.triggers
    );
    Ok(())
}

// Python: test_runway_capacity_hours_and_gap
#[test]
fn test_runway_capacity_hours_and_gap() -> TestResult {
    let now = t("2026-10-07T16:20:00Z")?;
    let rw = runway(&rows(fleet(vec![]))?, now)?;
    let close = |a: f64, b: f64| (a - b).abs() <= b.abs() * 1e-6;
    // a3, a2, a4, a6, a1, a5
    assert!(
        close(rw.left, 73.0 + 16.0 + 11.0 + 4.0 + 7.0 + 50.0),
        "{}",
        rw.left
    );
    assert_eq!(rw.rate_account.as_deref(), Some(A3));
    let rate = rw.rate.ok_or("no rate")?;
    assert!(close(rw.runway_h.ok_or("no runway")?, rw.left / rate));
    assert_eq!(rw.first_reset.as_ref().map(|(_, a)| a.as_str()), Some(GM));
    let gap = t("2026-10-09T07:00:00Z")?.seconds_since(now) / 3600.0;
    assert!(close(rw.gap_h.ok_or("no gap")?, gap));
    assert_eq!(rw.covers_gap, Some(false));
    Ok(())
}

// Python: test_alerts_week_thresholds_name_next_account_and_never_alert_on_5h
#[test]
fn test_alerts_week_thresholds_name_next_account_and_never_alert_on_5h() -> TestResult {
    let out: Map<String, Value> = usage_alerts(
        &rows(fleet(vec![gm_6030()]))?,
        t("2026-10-07T16:20:00Z")?,
        GM,
    )?
    .into_iter()
    .map(|(k, d)| (k, Value::String(d)))
    .collect();
    let wk: Vec<&Value> = out
        .iter()
        .filter(|(k, _)| k.starts_with("wk>=80"))
        .map(|(_, d)| d)
        .collect();
    assert!(!wk.is_empty() && wk[0].as_str().unwrap_or_default().contains(A3));
    assert!(!out.keys().any(|k| k.starts_with("wk>=90")));
    assert!(out.keys().any(|k| k.starts_with("cutover:")));
    let exhaust = fleet(vec![
        row(
            "2026-10-07T15:40:00Z",
            GM,
            json!(30),
            json!("2026-10-07T20:50:00Z"),
            json!(84),
            json!("2026-10-09T07:00:00Z"),
        ),
        row(
            "2026-10-07T16:20:00Z",
            GM,
            json!(70),
            json!("2026-10-07T20:50:00Z"),
            json!(84),
            json!("2026-10-09T07:00:00Z"),
        ),
    ]);
    let out = usage_alerts(&rows(exhaust)?, t("2026-10-07T16:21:00Z")?, GM)?;
    // 70% and rising at 60 %/h: no 5-hour alert (fad85e6a7a; it raised
    // `5h-exhaust:` before).
    assert!(!out.iter().any(|(k, _)| k.starts_with("5h-")), "{out:?}");
    let far = fleet(vec![
        row(
            "2026-10-07T14:00:00Z",
            GM,
            json!(1),
            json!("2026-10-07T20:50:00Z"),
            json!(84),
            json!("2026-10-09T07:00:00Z"),
        ),
        row(
            "2026-10-07T16:20:00Z",
            GM,
            json!(10),
            json!("2026-10-07T20:50:00Z"),
            json!(84),
            json!("2026-10-09T07:00:00Z"),
        ),
    ]);
    let out = usage_alerts(&rows(far)?, t("2026-10-07T16:21:00Z")?, GM)?;
    assert!(!out.iter().any(|(k, _)| k.starts_with("5h-")));
    Ok(())
}

// Python: test_alert_detail_fits_poller_cap
#[test]
fn test_alert_detail_fits_poller_cap() -> TestResult {
    for (k, d) in usage_alerts(
        &rows(fleet(vec![gm_6030()]))?,
        t("2026-10-07T16:20:00Z")?,
        GM,
    )? {
        let head: String = d.chars().take(DETAIL_MAX).collect();
        assert!(head.contains(A3), "{k}");
        // The poller's own alert() keeps the same head.
        assert!(
            alert("usage", &k, &d, "", "", 0.0).detail.contains(A3),
            "{k}"
        );
    }
    Ok(())
}

/// test_usage.py's `_env`: every usage path under `dir`, the account in claude.json.
fn env(dir: &Path, account: &str) -> TestResult<UsagePaths> {
    fs::create_dir_all(dir.join("inbox"))?;
    let paths = UsagePaths {
        ledger: dir.join("usage").join("ledger.jsonl"),
        cache: dir.join("inbox").join("statusline-usage.json"),
        claude_json: dir.join("claude.json"),
        probe_script: dir.join("usage-probe.sh"),
        probe_log: dir.join("inbox").join("usage-probe.log"),
    };
    fs::write(
        &paths.claude_json,
        json!({"oauthAccount": {"emailAddress": account}}).to_string(),
    )?;
    Ok(paths)
}

/// test_usage.py's `_cache`.
fn cache(paths: &UsagePaths, account: &str) -> TestResult {
    let payload = json!({"rate_limits": {"five_hour": {"used_percentage": 12.5, "resets_at": 1_791_400_000},
                                         "seven_day": {"used_percentage": 84, "resets_at": 1_791_500_000}}});
    fs::write(&paths.cache, format!("{account}\n{payload}\n"))?;
    Ok(())
}

fn wall_now() -> TestResult<UtcTime> {
    Ok(UtcTime::from_unix(SystemClock.now_unix())?)
}

// Python: test_sample_cache_records_matching_account_only
#[test]
fn test_sample_cache_records_matching_account_only() -> TestResult {
    let dir = tempfile::tempdir()?;
    let paths = env(dir.path(), GM)?;
    let now = wall_now()?;
    cache(&paths, "a1@example.com")?;
    assert!(sample_cache(&paths, now, None)?.is_none()); // cache written under another account
    cache(&paths, GM)?;
    let rec = sample_cache(&paths, now, None)?.ok_or("no sample")?;
    assert_eq!(rec.source, "statusline-cache");
    assert_eq!(rec.pctwk, json!(84));
    assert_eq!(
        rec.resetwk,
        Some(UtcTime::from_unix(1_791_500_000.0)?.iso())
    );
    assert!(sample_cache(&paths, now, None)?.is_none()); // unchanged reading is not re-recorded
    Ok(())
}

// Python: test_cache_rejected_when_windows_equal_previous_accounts
#[test]
fn test_cache_rejected_when_windows_equal_previous_accounts() -> TestResult {
    let dir = tempfile::tempdir()?;
    let paths = env(dir.path(), GM)?;
    let now = wall_now()?;
    let old = UtcTime::from_unix(1_791_500_000.0)?.iso();
    let five = UtcTime::from_unix(1_791_400_000.0)?.iso();
    let hour_ago = UtcTime::from_unix(now.timestamp() - 3600.0)?.iso();
    append_ledger(
        &paths.ledger,
        &row(&hour_ago, A3, json!(5), json!(five), json!(27), json!(old)),
    )?;
    cache(&paths, GM)?; // stale carry-over right after /login
    assert!(sample_cache(&paths, now, None)?.is_none());
    Ok(())
}

// Python: test_poll_step_probes_on_account_change_and_failure_cannot_break_cycle
#[test]
fn test_poll_step_probes_on_account_change_and_failure_cannot_break_cycle() -> TestResult {
    let dir = tempfile::tempdir()?;
    let paths = env(dir.path(), GM)?;
    let probe = RecordingProbe::default();
    let mut state = json!({"usage": {"account": A3, "since": 0}})
        .as_object()
        .cloned()
        .unwrap_or_default();
    let now = 1_791_380_000.0;
    let idle = [("tm-x".to_owned(), "%1".to_owned())];
    poll_step(&paths, &probe, &mut state, now, &idle, false)?;
    assert_eq!(probe.launched(), [["tm-x", "%1", GM].map(str::to_owned)]);
    assert_eq!(state["usage"]["pending"], json!(true));
    poll_step(&paths, &probe, &mut state, now + 600.0, &idle, false)?;
    assert_eq!(probe.launched().len(), 2); // still pending: retry (max 3)
    poll_step(&paths, &probe, &mut state, now + 700.0, &[], false)?;
    assert_eq!(probe.launched().len(), 2); // no idle pane: never types

    // The prototype injects a raising sampler; here the ledger is not UTF-8.
    fs::create_dir_all(paths.ledger.parent().ok_or("ledger dir")?)?;
    fs::write(&paths.ledger, b"\xff\xfe\n")?;
    let (alerts, log) = usage_step(
        &paths,
        &probe as &dyn ProbeLauncher,
        &mut Map::new(),
        0.0,
        &[],
        false,
    );
    assert!(alerts.is_empty());
    assert!(
        log.iter().any(|l| l.starts_with("usage sampler ERROR ")),
        "{log:?}"
    );
    Ok(())
}

// Python: test_poll_step_probes_hourly_not_more
#[test]
fn test_poll_step_probes_hourly_not_more() -> TestResult {
    let dir = tempfile::tempdir()?;
    let paths = env(dir.path(), GM)?;
    let probe = RecordingProbe::default();
    let mut state = Map::new();
    let now = 1_791_380_000.0;
    let idle = [("tm-x".to_owned(), "%1".to_owned())];
    for dt in [0.0, 600.0, 1200.0, 3700.0] {
        poll_step(&paths, &probe, &mut state, now + dt, &idle, false)?;
    }
    assert_eq!(probe.launched().len(), 2); // at t=0 and t>=3600
    Ok(())
}

/// #9801: `from_unix` multiplied the seconds by 1e6 unchecked, which panics in
/// a debug build for a time above about 9.2e12 s. Every such time is outside
/// years 1-9999, so it is `OutOfRange`.
#[test]
fn from_unix_beyond_the_i64_microsecond_range_is_out_of_range_not_a_panic() {
    for t in [1e13, -1e13, 9.3e12, -9.3e12, 5e14, 1e15, f64::MAX] {
        assert!(
            matches!(UtcTime::from_unix(t), Err(UsageError::OutOfRange)),
            "{t}"
        );
    }
}

// Python: test_burn_rate_empty_window_returns_none
#[test]
fn test_burn_rate_empty_window_returns_none() -> TestResult {
    // Every sample older than the burn span leaves no points (21ff48cf5b).
    let now = t("2026-12-01T00:00:00Z")?;
    let old = rows(vec![row(
        "2026-10-07T13:09:00Z",
        "a",
        json!(3),
        json!("2026-10-07T17:59:00Z"),
        json!(1),
        json!("2026-10-13T10:59:00Z"),
    )])?;
    assert!(burn_rate(&old, "a", now, Window::FiveHour)?.is_none());
    assert!(burn_rate(&old, "a", now, Window::Week)?.is_none());
    Ok(())
}

// Python: test_burn_rate_short_pair_widens_to_long_window
#[test]
fn test_burn_rate_short_pair_widens_to_long_window() -> TestResult {
    // 72% then 73% 13 min apart is quantization noise; use the 15 h run (653462c481).
    let rw = json!("2026-11-27T12:00:00Z");
    let all = vec![
        row(
            "2026-11-21T00:00:00Z",
            "a@example.com",
            json!(0),
            Value::Null,
            json!(60),
            rw.clone(),
        ),
        row(
            "2026-11-21T14:47:00Z",
            "a@example.com",
            json!(0),
            Value::Null,
            json!(72),
            rw.clone(),
        ),
        row(
            "2026-11-21T15:00:00Z",
            "a@example.com",
            json!(0),
            Value::Null,
            json!(73),
            rw,
        ),
    ];
    let now = t("2026-11-21T15:00:00Z")?;
    let b = burn_rate(&rows(all.clone())?, "a@example.com", now, Window::Week)?.ok_or("no rate")?;
    assert!(
        (b.rate - 13.0 / 15.0).abs() <= 13.0 / 15.0 * 0.01,
        "{}",
        b.rate
    );
    assert_eq!(b.first.0, t("2026-11-21T00:00:00Z")?);
    // A gap past the run's maximum is ignored when widening; no older sample: none.
    let short = rows(all[1..].to_vec())?;
    assert!(burn_rate(&short, "a@example.com", now, Window::Week)?.is_none());
    Ok(())
}

// Python: test_relative_hours_boundaries_and_stable_fingerprint
#[test]
fn test_relative_hours_boundaries_and_stable_fingerprint() -> TestResult {
    let now = t("2026-11-21T15:00:00Z")?;
    let h = |x: f64| now.plus_hours(x);
    assert_eq!(in_text(Some(h(25.0 / 60.0)?), now, false), "in 25 min");
    assert_eq!(in_text(Some(h(47.0)?), now, false), "in 47 h");
    assert_eq!(in_text(Some(h(29.0)?), now, true), "in ~29 h");
    assert_eq!(in_text(Some(h(72.0)?), now, false), "in 72 h");
    assert_eq!(in_text(Some(h(76.0)?), now, false), "in 3 d 4 h");
    assert_eq!(in_text(Some(h(-1.0)?), now, false), "now");
    let rw = json!("2026-11-24T15:00:00Z");
    let mk = |ts: &str| {
        rows(vec![row(
            ts,
            "a@example.com",
            json!(0),
            Value::Null,
            json!(95),
            rw.clone(),
        )])
    };
    let a1 = usage_alerts(&mk("2026-11-21T15:00:00Z")?, now, "a@example.com")?;
    let now2 = h(1.0)?;
    let a2 = usage_alerts(&mk("2026-11-21T16:00:00Z")?, now2, "a@example.com")?;
    let keys = |a: &[(String, String)]| a.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>();
    assert!(!a1.is_empty() && keys(&a1) == keys(&a2));
    assert!(a1[0].1.contains("resets in 72 h"), "{a1:?}");
    assert!(a2[0].1.contains("resets in 71 h"), "{a2:?}");
    Ok(())
}

/// test_usage.py's `SAMPLE` and `CAP` (#12030 P3c2).
const SAMPLE: &str = "  Current session\n  \u{2588}\u{2588}\u{2588}\u{2588}\u{258c}   9% used\n  Resets 4:50pm (America/New_York)\n  Current week (all models)\n  \u{2588}\u{2588}\u{2588}\u{2588}   84% used\n  Resets Oct 9 at 3am (America/New_York)";
const CAP: &str = "2026-10-07T16:12:00Z";

// Python: test_parse_usage_capture_sample
#[test]
fn test_parse_usage_capture_sample() -> TestResult {
    let d = parse_usage_capture(SAMPLE, t(CAP)?)?.ok_or("no reading")?;
    assert_eq!(
        (d.pct5h, d.reset5h.as_deref()),
        (json!(9), Some("2026-10-07T20:50:00Z"))
    );
    assert_eq!(
        (d.pctwk, d.resetwk.as_deref()),
        (json!(84), Some("2026-10-09T07:00:00Z"))
    );
    Ok(())
}

// Python: test_parse_usage_capture_model_block_and_garbage
#[test]
fn test_parse_usage_capture_model_block_and_garbage() -> TestResult {
    let text = format!(
        "{SAMPLE}\n  Current week (Fable)\n  0% used\n  Resets Oct 9 at 3am (America/New_York)"
    );
    let d = parse_usage_capture(&text, t(CAP)?)?.ok_or("no reading")?;
    let mut fable = Map::new();
    fable.insert("fable".to_owned(), json!(0));
    assert!(d.weekly_models == fable && d.pctwk == json!(84));
    assert!(parse_usage_capture("no figures here", t(CAP)?)?.is_none());
    Ok(())
}

// Python: test_time_only_reset_rolls_to_next_day
#[test]
fn test_time_only_reset_rolls_to_next_day() -> TestResult {
    let got = parse_reset(
        "Resets 4:50pm (America/New_York)",
        t("2026-10-07T21:00:00Z")?,
    )?;
    assert_eq!(
        got.map(UtcTime::iso).as_deref(),
        Some("2026-10-08T20:50:00Z")
    );
    Ok(())
}

// Python: test_missing_5h_value_is_normal_everywhere
#[test]
fn test_missing_5h_value_is_normal_everywhere() -> TestResult {
    // A weekly-only capture parses (#12030 P3c2); a weekly-only reading
    // summarises, plans and alerts (fad85e6a7a).
    let cap = "  Current week (all models)\n  \u{2588}\u{2588}\u{2588}\u{2588}   84% used\n  Resets Oct 9 at 3am (America/New_York)";
    let d = parse_usage_capture(cap, t(CAP)?)?.ok_or("no reading")?;
    assert!(d.pctwk == json!(84) && d.pct5h.is_null() && d.reset5h.is_none());
    let now = t("2026-10-07T16:20:00Z")?;
    let weekly_only = rows(vec![
        json!({"ts": "2026-10-07T16:00:00Z", "account": "w@example.com",
        "pctwk": 40, "resetwk": "2026-10-13T10:00:00Z", "source": "usage-cmd"}),
    ])?;
    let summary = format_summary(&weekly_only, now, None)?;
    assert!(summary.contains("w@example.com") && !summary.contains("5h"));
    assert!(!plan(&weekly_only, now, Some("w@example.com"))?.need);
    assert!(usage_alerts(&weekly_only, now, "w@example.com")?.is_empty());
    Ok(())
}

// Python: test_summary_says_reset_passed_for_a_past_reset
#[test]
fn test_summary_says_reset_passed_for_a_past_reset() -> TestResult {
    let rows = rows(vec![
        row(
            "2026-11-15T10:58:00Z",
            "old@example.com",
            json!(0),
            Value::Null,
            json!(50),
            json!("2026-11-20T10:00:00Z"),
        ),
        row(
            "2026-11-21T15:00:00Z",
            "cur@example.com",
            json!(0),
            Value::Null,
            json!(40),
            json!("2026-11-23T15:00:00Z"),
        ),
    ])?;
    let out = format_summary(&rows, t("2026-11-21T15:30:00Z")?, Some("cur@example.com"))?;
    assert!(out.contains("reset passed") && !out.contains("resets now"));
    assert!(out.contains("resets in 48 h"));
    Ok(())
}

fn weekly(pctwk: i64, resetwk: &str) -> CacheData {
    CacheData {
        pct5h: Value::Null,
        reset5h: None,
        pctwk: json!(pctwk),
        resetwk: Some(resetwk.to_owned()),
        weekly_models: Map::new(),
    }
}

const OLD: &str = "old@example.com";

/// A ledger holding `OLD`'s reading of 84% resetting 2026-11-30T15:00:00Z.
fn old_meter(dir: &Path) -> TestResult<UsagePaths> {
    let paths = env(dir, GM)?;
    let old = row(
        "2026-11-25T23:48:22Z",
        OLD,
        Value::Null,
        Value::Null,
        json!(84),
        json!("2026-11-30T15:00:00Z"),
    );
    append_ledger(&paths.ledger, &old)?;
    Ok(paths)
}

// Python: test_misattributed_reading_after_account_change_is_refused
#[test]
fn test_misattributed_reading_after_account_change_is_refused() -> TestResult {
    let dir = tempfile::tempdir()?;
    let paths = old_meter(dir.path())?;
    let data = weekly(84, "2026-11-30T14:59:00Z");
    let when = t("2026-11-25T23:54:29Z")?;
    let ledger = read_ledger(&paths.ledger)?;
    let got = record_outcome(
        &paths.ledger,
        "b@example.com",
        "usage-cmd",
        when,
        &data,
        &ledger,
        true,
    )?;
    let Outcome::Refused(prev) = got else {
        return Err(format!("not refused: {got:?}").into());
    };
    let text = refusal_text("usage-cmd", "b@example.com", &data, &prev);
    assert!(text.contains(&format!("matches {OLD}")), "{text}");
    assert_eq!(read_ledger(&paths.ledger)?.len(), 1);
    Ok(())
}

// Python: test_genuine_new_account_reading_is_accepted
#[test]
fn test_genuine_new_account_reading_is_accepted() -> TestResult {
    let dir = tempfile::tempdir()?;
    let paths = old_meter(dir.path())?;
    let fresh = weekly(0, "2026-11-27T07:00:00Z");
    let ledger = read_ledger(&paths.ledger)?;
    let when = t("2026-11-25T23:55:57Z")?;
    let got = record_outcome(
        &paths.ledger,
        "b@example.com",
        "usage-cmd",
        when,
        &fresh,
        &ledger,
        true,
    )?;
    let Outcome::Written(rec) = got else {
        return Err(format!("not written: {got:?}").into());
    };
    assert_eq!(rec.pctwk, json!(0));
    // Same figures as the old account but outside the window: accepted.
    let same = weekly(84, "2026-11-30T15:00:00Z");
    let ledger = read_ledger(&paths.ledger)?;
    let when = t("2026-11-26T01:00:00Z")?;
    let got = record_outcome(
        &paths.ledger,
        "c@example.com",
        "usage-cmd",
        when,
        &same,
        &ledger,
        true,
    )?;
    assert!(matches!(got, Outcome::Written(_)), "{got:?}");
    Ok(())
}

/// #12030 (45a62e8470): a row carrying a truthy `invalid` stays in the file
/// but `read_ledger` skips it; a falsy `invalid` is kept.
#[test]
fn read_ledger_skips_invalid_rows() -> TestResult {
    let dir = tempfile::tempdir()?;
    let paths = old_meter(dir.path())?;
    let mut bad = row(
        "2026-11-25T23:54:29Z",
        "b@example.com",
        Value::Null,
        Value::Null,
        json!(84),
        json!("2026-11-30T14:59:00Z"),
    );
    bad["invalid"] = json!(true);
    bad["invalid_reason"] = json!("old meter");
    append_ledger(&paths.ledger, &bad)?;
    let mut kept = bad.clone();
    kept["account"] = json!("c@example.com");
    kept["invalid"] = json!(false);
    append_ledger(&paths.ledger, &kept)?;
    let accounts: Vec<String> = read_ledger(&paths.ledger)?
        .into_iter()
        .map(|r| r.account)
        .collect();
    assert_eq!(accounts, [OLD, "c@example.com"]);
    Ok(())
}

/// #12030 P3c0: as `usage.py`, the previous row's weekly reset is parsed only
/// once the weekly percents are within `CARRYOVER_PCT`, so an unparseable but
/// non-empty `resetwk` on a row 10 points away is "not carried over", not an
/// error, and the reading is written.
#[test]
fn carryover_skips_unparseable_prev_reset_when_pct_differs() -> TestResult {
    let dir = tempfile::tempdir()?;
    let paths = env(dir.path(), GM)?;
    let old = row(
        "2026-11-25T23:48:22Z",
        OLD,
        Value::Null,
        Value::Null,
        json!(74),
        json!("not a timestamp"),
    );
    append_ledger(&paths.ledger, &old)?;
    let ledger = read_ledger(&paths.ledger)?;
    let data = weekly(84, "2026-11-30T14:59:00Z");
    let when = t("2026-11-25T23:54:29Z")?;
    let got = record_outcome(
        &paths.ledger,
        "b@example.com",
        "usage-cmd",
        when,
        &data,
        &ledger,
        true,
    )?;
    assert!(matches!(got, Outcome::Written(_)), "{got:?}");
    Ok(())
}

fn ingest(paths: &UsagePaths, account: &str) -> TestResult<trusty_architect::writers::Outcome> {
    let args: Vec<String> = ["ingest", "--account", account].map(str::to_owned).to_vec();
    let mut stdin = SAMPLE.as_bytes();
    Ok(cli::run(
        &args,
        &mut stdin,
        paths,
        t("2026-10-07T16:12:00Z")?,
    ))
}

// Python: test_ingest_refuses_non_email_account_label
#[test]
fn test_ingest_refuses_non_email_account_label() -> TestResult {
    let dir = tempfile::tempdir()?;
    let paths = env(dir.path(), GM)?;
    let refused = ingest(&paths, "acct6")?;
    assert_eq!(refused.code, 1);
    assert!(
        refused.stderr.contains("not an email"),
        "{}",
        refused.stderr
    );
    assert!(read_ledger(&paths.ledger)?.is_empty());
    let kept = ingest(&paths, "a@example.com")?;
    assert_eq!(kept.code, 0, "{kept:?}");
    assert_eq!(read_ledger(&paths.ledger)?.len(), 1);
    Ok(())
}

// Python: test_invalidate_row_hides_it_and_keeps_the_reason
#[test]
fn test_invalidate_row_hides_it_and_keeps_the_reason() -> TestResult {
    let dir = tempfile::tempdir()?;
    let paths = env(dir.path(), GM)?;
    let (rw_old, rw_new) = (json!("2026-11-30T15:00:00Z"), json!("2026-11-30T14:59:00Z"));
    let null = Value::Null;
    let old = row(
        "2026-11-25T23:48:22Z",
        OLD,
        null.clone(),
        null.clone(),
        json!(84),
        rw_old,
    );
    let mut bad = row(
        "2026-11-25T23:54:29Z",
        "b@example.com",
        null.clone(),
        null,
        json!(84),
        rw_new,
    );
    bad["source"] = json!("usage-cmd");
    append_ledger(&paths.ledger, &old)?;
    append_ledger(&paths.ledger, &bad)?;
    let n = invalidate_row(
        &paths.ledger,
        "2026-11-25T23:54:29Z",
        "b@example.com",
        "old meter",
    )?;
    assert_eq!(n, 1);
    let accounts: Vec<String> = read_ledger(&paths.ledger)?
        .into_iter()
        .map(|r| r.account)
        .collect();
    assert_eq!(accounts, [OLD]);
    let raw: Vec<Value> = fs::read_to_string(&paths.ledger)?
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    assert_eq!(raw[1]["invalid"], json!(true));
    assert_eq!(raw[1]["invalid_reason"], json!("old meter"));
    assert_eq!(
        invalidate_row(
            &paths.ledger,
            "2026-11-25T23:54:29Z",
            "b@example.com",
            "again"
        )?,
        0
    );
    Ok(())
}
