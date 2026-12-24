//! #12301 wire-3d: the per-step parity section and its kind-to-step table.
//!
//! Why: the Architect judges each ledger step on its alerts, its state keys
//! and the factory tap; a cycle with no live side must never count as a
//! match, and a kind two code paths raise must never be credited to one step.
//! What: the table against the `alert` calls in `src/`, then `tally` over
//! hand-built shadow records and live rows, and the rendered section.
//! Test: this file.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use common::{key, record};
use serde_json::{Map, Value, json};
use trusty_architect::poller::steps::ledger_trace::{LedgerTrace, LiveTrace, PyFactory, TapTrace};
use trusty_architect::sched::cutover::Thresholds;
use trusty_architect::sched::parity::{self, LiveAlert};
use trusty_architect::sched::parity_step::{Outcome, Row, StepReport, tally};
use trusty_architect::sched::parity_step_kinds::{
    Attribution, STEP_KINDS, UNATTRIBUTED, attribute,
};
use trusty_architect::sched::shadow::{ShadowAlert, ShadowRecord};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// 2026-11-30T08:00:00Z.
const T: i64 = 1_796_025_600;

fn live(ts: i64, kind: &str) -> LiveAlert {
    live_in(ts, "", kind)
}

/// A live row of `session`.
fn live_in(ts: i64, session: &str, kind: &str) -> LiveAlert {
    LiveAlert {
        ts,
        key: ShadowAlert {
            session: session.to_owned(),
            kind: kind.to_owned(),
        },
        fingerprint: Some("f".to_owned()),
    }
}

/// `r` with an empty ledger trace: the cycle ran the Rust ledger steps.
fn traced(mut r: ShadowRecord) -> ShadowRecord {
    r.ledger = Some(LedgerTrace::default());
    r
}

fn map(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

/// A trace with the Rust `state`, the live reads and the `taps`.
fn trace(state: Option<Value>, live: Option<LiveTrace>, taps: Vec<TapTrace>) -> LedgerTrace {
    LedgerTrace {
        steps: Vec::new(),
        taps,
        state: state.map(map),
        live,
        unreadable: 0,
    }
}

/// Live reads at the cycle's `now`: the state and the live poller's stamp.
fn reads(state: Value, overdue: &[&str]) -> LiveTrace {
    LiveTrace {
        now_ms: T * 1000,
        state: Some(map(state)),
        state_error: None,
        state_mtime_ms: Some(T * 1000 - 1000),
        factory: Some(PyFactory {
            ts_ms: T * 1000,
            overdue: overdue.iter().map(|s| (*s).to_owned()).collect(),
        }),
        factory_error: None,
    }
}

/// The factory tap with `alerts` alert keys and these overdue sessions.
fn tap(alerts: usize, overdue: &[&str]) -> TapTrace {
    TapTrace {
        step: "factory_overdue".to_owned(),
        error: None,
        alerts: (0..alerts)
            .map(|_| key("", "factory_overdue", "fp"))
            .collect(),
        text: vec![("pm-beta".to_owned(), format!("cue {alerts}"))],
        overdue: overdue.iter().map(|s| (*s).to_owned()).collect(),
        unparsed: 0,
    }
}

fn with(trace: LedgerTrace) -> ShadowRecord {
    let mut r = record(T, Vec::new(), Vec::new());
    r.ledger = Some(trace);
    r
}

fn run(records: &[ShadowRecord], rows: &[LiveAlert]) -> StepReport {
    let refs: Vec<&ShadowRecord> = records.iter().collect();
    tally(&refs, rows)
}

fn row(compared: u64, differed: u64, not_compared: u64) -> Row {
    Row {
        compared,
        differed,
        not_compared,
    }
}

#[test]
fn step_kind_table_has_no_kind_in_two_steps() {
    let mut steps: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for (step, kind, _) in STEP_KINDS {
        steps.entry(kind).or_default().insert(step);
    }
    for (kind, owners) in &steps {
        assert_eq!(owners.len(), 1, "{kind} belongs to {owners:?}");
    }
    let names: BTreeSet<&str> = STEP_KINDS.iter().map(|(s, _, _)| *s).collect();
    assert_eq!(names.len(), STEP_KINDS.len(), "one entry per step");
}

/// Every `.rs` file under `dir` that is not a test file.
fn sources(dir: &Path, out: &mut Vec<std::path::PathBuf>) -> std::io::Result<()> {
    for e in fs::read_dir(dir)? {
        let p = e?.path();
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        if p.is_dir() {
            if name != "tests" {
                sources(&p, out)?;
            }
        } else if name.ends_with(".rs")
            && !name.ends_with("tests.rs")
            && !name.ends_with("_test.rs")
        {
            out.push(p);
        }
    }
    Ok(())
}

/// The table is read off the code: each kind's literal `alert` calls in
/// `src/` are in exactly its step's file, plus the other emitter
/// `UNATTRIBUTED` names for it.
#[test]
fn step_kind_table_matches_the_alert_calls_in_src() -> TestResult {
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    sources(&crate_dir.join("src"), &mut files)?;
    let mut found: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for f in files {
        let text = fs::read_to_string(&f)?;
        let rel = f
            .strip_prefix(crate_dir)?
            .to_string_lossy()
            .replace('\\', "/");
        for (at, _) in text.match_indices("alert(") {
            let rest = text[at + "alert(".len()..].trim_start();
            if let Some(lit) = rest.strip_prefix('"').and_then(|r| r.split('"').next()) {
                found.entry(lit.to_owned()).or_default().insert(rel.clone());
            }
        }
    }
    for (step, kind, file) in STEP_KINDS {
        let mut want = BTreeSet::from([file.to_owned()]);
        for (k, why) in UNATTRIBUTED {
            if k == kind {
                let path = why.split(' ').next().unwrap_or_default();
                assert!(path.starts_with("src/"), "{kind}: {why}");
                want.insert(path.to_owned());
            }
        }
        assert_eq!(found.get(kind), Some(&want), "{step}: {kind}");
    }
    Ok(())
}

#[test]
fn shared_kinds_are_unattributed() {
    assert_eq!(attribute("reminder"), Attribution::Unattributed);
    assert_eq!(attribute("ledger_shim"), Attribution::Unattributed);
    // #11826: the headline excludes ctxwatch; the step gate does too.
    assert_eq!(attribute("ctxwatch"), Attribution::Unattributed);
    assert_eq!(
        attribute("session_exited"),
        Attribution::Step("exited_step")
    );
    assert_eq!(attribute("dream"), Attribution::Step("dream"));
    assert_eq!(attribute("band"), Attribution::Other);
    // #12301: C covers it.
    assert_eq!(attribute("factory_overdue"), Attribution::Other);
}

/// By kind, inside each record's window, order and fingerprint ignored;
/// a kind no side raised in a cycle is not compared; shared kinds are
/// counted apart; a record without keys compares no step.
#[test]
fn step_parity_counts_alerts_per_step_by_kind_and_window() {
    let rust0 = vec![
        key("", "session_exited", "S1@a"),
        key("", "dream", "dream|2026-11-30"),
        key("", "band", "b"),
        key("", "reminder", "r"),
        key("", "factory_overdue", "fo"),
    ];
    let mut no_keys = traced(record(T + 120, Vec::new(), Vec::new()));
    no_keys.alert_keys = None;
    let records = [
        traced(record(T, rust0, Vec::new())),
        traced(record(T + 60, Vec::new(), Vec::new())),
        no_keys,
    ];
    let rows = [
        live(T + 2, "factory_overdue"),
        live(T + 5, "dream"),
        live(T + 10, "session_exited"),
        live(T + 20, "reminder"),
        live(T + 30, "stale_tasks"),
        live(T + 60, "dream"),
    ];
    let rep = run(&records, &rows);
    assert_eq!(rep.alerts["dream"], row(2, 1, 1));
    assert_eq!(rep.alerts["exited_step"], row(1, 0, 2));
    assert_eq!(rep.alerts["stale_tasks"], row(1, 1, 2));
    assert_eq!(rep.alerts["il_cron"], row(0, 0, 3));
    assert!(!rep.alerts.contains_key("reminder"), "unattributed");
    assert!(
        !rep.alerts.contains_key("factory_overdue"),
        "not attributed"
    );
    let d = rep.alert_rows["dream"];
    assert_eq!((d.matched, d.rust_only, d.python_only), (1, 0, 1));
    assert_eq!(rep.unattributed["reminder"], (1, 1));
}

/// #12301: rows match by (session, kind), never by count: Rust `S1` and
/// live `S2` of one kind in one window differ.
#[test]
fn step_parity_alerts_match_by_session_and_kind() {
    let records = [
        traced(record(T, vec![key("S1", "dream", "a")], Vec::new())),
        traced(record(T + 60, vec![key("S1", "dream", "b")], Vec::new())),
    ];
    let rows = [
        live_in(T + 5, "S2", "dream"),
        live_in(T + 65, "S1", "dream"),
    ];
    let rep = run(&records, &rows);
    assert_eq!(rep.alerts["dream"], row(2, 1, 0));
    let d = rep.alert_rows["dream"];
    assert_eq!((d.matched, d.rust_only, d.python_only), (1, 1, 1));
}

/// #12301: a record with no ledger trace compares no step, even with
/// matching rows on both sides.
#[test]
fn step_parity_cycle_without_a_ledger_trace_compares_no_step() {
    let records = [record(T, vec![key("S1", "dream", "a")], Vec::new())];
    let rep = run(&records, &[live_in(T + 5, "S1", "dream")]);
    assert_eq!(rep.alerts["dream"], row(0, 0, 1));
    assert_eq!(rep.alerts["exited_step"], row(0, 0, 1));
    assert!(
        !rep.alert_rows.contains_key("dream"),
        "{:?}",
        rep.alert_rows
    );
}

/// #12301: a live `poll-state.json` older than two poll intervals (120 s
/// with no interval), or with no mtime, is another cycle's: not compared.
/// A fresh one is still compared.
#[test]
fn step_parity_stale_live_state_is_not_compared() {
    let state = json!({"dream": {"last": "2026-11-30"}});
    let at = |mtime: Option<i64>, interval_s: u64| {
        let live = LiveTrace {
            state_mtime_ms: mtime.map(|s| s * 1000),
            ..reads(state.clone(), &[])
        };
        let mut r = with(trace(Some(state.clone()), Some(live), Vec::new()));
        r.interval_s = interval_s;
        r
    };
    let records = [
        at(Some(T - 119), 60),
        at(Some(T - 121), 60),
        at(None, 60),
        at(Some(T - 100), 0),
        at(Some(T - 121), 0),
    ];
    let rep = run(&records, &[]);
    assert_eq!(rep.state["dream"], row(2, 0, 3));
}

/// #12301 ruling E: the live poller stamps `factory-check.json` in its own
/// cycle, so C accepts a stamp up to two poll intervals from the cycle's
/// `now`, as B does for the live state. Red with the old one-second bound.
#[test]
fn step_parity_tap_accepts_the_live_stamp_within_two_intervals() {
    let at = |ts: i64| {
        let live = LiveTrace {
            factory: Some(PyFactory {
                ts_ms: ts * 1000,
                overdue: vec!["pm-beta".to_owned()],
            }),
            ..reads(json!({}), &[])
        };
        let mut r = with(trace(
            Some(json!({})),
            Some(live),
            vec![tap(1, &["pm-beta"])],
        ));
        r.interval_s = 60;
        r
    };
    let rep = run(&[at(T - 45), at(T - 120), at(T - 121)], &[]);
    assert_eq!(rep.tap_alert, row(2, 0, 1));
    assert_eq!(rep.tap_sessions, row(2, 0, 1));
}

/// A traced record whose Rust and live states hold only these `exited` values.
fn exited_case(rust: Value, live: Value) -> ShadowRecord {
    let side = |e: Value| json!({ "exited": e });
    with(trace(
        Some(side(rust)),
        Some(reads(side(live), &[])),
        Vec::new(),
    ))
}

/// #12301 (Architect 20:47Z): `exited` compares the session set and each
/// entry without `at`; the detection time alone never differs.
#[test]
fn step_parity_exited_ignores_the_detection_time() {
    let records = [
        exited_case(
            json!({"tm-a": {"at": "2026-11-30T08:00:00Z"}}),
            json!({"tm-a": {"at": "2026-11-30T08:00:30Z"}}),
        ),
        exited_case(
            json!({"tm-a": {"at": "x", "state": "exited", "status": "Exited: gone"}}),
            json!({"tm-a": {"at": "x", "state": "exited", "status": "Exited: shell"}}),
        ),
    ];
    let rep = run(&records, &[]);
    assert_eq!(rep.state["exited"], row(2, 1, 0));
}

/// A session on one side only differs; a malformed `exited` differs even
/// when both sides hold the same bytes.
#[test]
fn step_parity_exited_session_on_one_side_differs() {
    let one = json!({"tm-a": {"at": "x"}});
    let records = [
        exited_case(
            one.clone(),
            json!({"tm-a": {"at": "x"}, "tm-b": {"at": "x"}}),
        ),
        exited_case(one, json!({})),
        exited_case(json!({"tm-a": "x"}), json!({"tm-a": "x"})),
        exited_case(json!([]), json!([])),
    ];
    let rep = run(&records, &[]);
    assert_eq!(rep.state["exited"], row(4, 4, 0));
}

/// #12301 (Architect 20:23Z): a cycle with no live row is "not compared",
/// never compared or matched, for A, B and C.
#[test]
fn step_parity_cycle_without_a_live_row_is_not_compared() {
    let stale = LiveTrace {
        factory: Some(PyFactory {
            ts_ms: (T - 121) * 1000,
            overdue: vec!["pm-beta".to_owned()],
        }),
        ..reads(json!({}), &[])
    };
    let records = [
        record(T, Vec::new(), Vec::new()),
        with(trace(Some(json!({})), None, vec![tap(1, &["pm-beta"])])),
        with(trace(
            Some(json!({})),
            Some(stale),
            vec![tap(1, &["pm-beta"])],
        )),
    ];
    let rep = run(&records, &[]);
    assert_eq!(rep.alerts["dream"], row(0, 0, 3));
    assert_eq!(rep.tap_alert, row(0, 0, 3));
    assert_eq!(rep.tap_sessions, row(0, 0, 3));
    // The third record's state has a live side: only the first two are not compared.
    assert_eq!(rep.state["dream"], row(1, 0, 2));
    assert_eq!(rep.tap_alert.match_pct(), None);
    assert!((rep.alerts["dream"].not_compared_pct() - 100.0).abs() < 1e-9);
}

#[test]
fn step_parity_compares_state_by_value() {
    let rust = json!({"dream": {"last": "2026-11-30"}, "exited": {}});
    let live_state = json!({"dream": {"last": "2026-11-30"}, "exited": {"tm-a": {"at": "x"}}});
    let rec = with(trace(Some(rust), Some(reads(live_state, &[])), Vec::new()));
    let rep = run(&[rec], &[]);
    assert_eq!(
        rep.state["morning_brief"],
        row(1, 0, 0),
        "absent on both sides"
    );
    assert_eq!(rep.state["dream"], row(1, 0, 0));
    assert_eq!(rep.state["exited"], row(1, 1, 0));
}

/// A live read error, a missing Rust state and an unreadable ledger line
/// are each a difference, never a match.
#[test]
fn step_parity_state_read_error_is_a_difference() {
    let failed = LiveTrace {
        state: None,
        state_error: Some("inbox/poll-state.json: missing".to_owned()),
        ..reads(json!({}), &[])
    };
    let mut unreadable = trace(Some(json!({})), Some(reads(json!({}), &[])), Vec::new());
    unreadable.unreadable = 1;
    let records = [
        with(trace(Some(json!({})), Some(failed), Vec::new())),
        with(trace(None, Some(reads(json!({}), &[])), Vec::new())),
        with(unreadable),
    ];
    let rep = run(&records, &[]);
    for k in ["morning_brief", "dream", "exited"] {
        assert_eq!(rep.state[k], row(3, 3, 0), "{k}");
    }
}

/// Presence: a non-empty `overdue` means exactly one alert. Sessions: the
/// sets, order ignored. The cue text is never compared.
#[test]
fn step_parity_compares_the_tap_with_the_factory_check() {
    let case = |py: &[&str], t: TapTrace| {
        with(trace(Some(json!({})), Some(reads(json!({}), py)), vec![t]))
    };
    let records = [
        case(&["pm-beta"], tap(1, &["pm-beta"])),
        case(&[], tap(0, &[])),
        case(&["a", "b"], tap(1, &["b", "a"])),
        case(&["a"], tap(0, &[])),
        case(&["a"], tap(1, &["b"])),
        case(&[], tap(2, &[])),
    ];
    let rep = run(&records, &[]);
    assert_eq!(rep.tap_alert, row(6, 2, 0));
    assert_eq!(rep.tap_sessions, row(6, 2, 0));
}

/// A stamp read error, no stamp, no tap, a tap error and an alert row
/// that did not parse are each a difference.
#[test]
fn step_parity_tap_errors_are_differences() {
    let ok = || reads(json!({}), &["pm-beta"]);
    let unread = LiveTrace {
        factory: None,
        factory_error: Some("shadow/factory-check.json: not JSON".to_owned()),
        ..ok()
    };
    let none = LiveTrace {
        factory: None,
        ..ok()
    };
    let mut failed = tap(0, &[]);
    failed.error = Some("factory tasks ERROR ConfigError: x".to_owned());
    let mut unparsed = tap(1, &["pm-beta"]);
    unparsed.unparsed = 1;
    let records = [
        with(trace(None, Some(unread), vec![tap(1, &["pm-beta"])])),
        with(trace(None, Some(none), vec![tap(1, &["pm-beta"])])),
        with(trace(None, Some(ok()), Vec::new())),
        with(trace(None, Some(ok()), vec![failed])),
        with(trace(None, Some(ok()), vec![unparsed])),
    ];
    let rep = run(&records, &[]);
    assert_eq!(rep.tap_alert, row(5, 5, 0));
    assert_eq!(rep.tap_sessions, row(5, 5, 0));
}

/// The section prints three counts, the match rate, the not-compared share
/// (flagged above 5%) and the verdict per row; a report with no ledger
/// trace prints no section.
#[test]
fn step_parity_section_renders_rates_and_flags() {
    let rust = json!({"dream": {"last": "2026-11-30"}});
    let good = || {
        with(trace(
            Some(rust.clone()),
            Some(reads(rust.clone(), &[])),
            vec![tap(0, &[])],
        ))
    };
    let records = [good(), good()];
    let th = Thresholds {
        min_cycles: 2,
        ..Thresholds::default()
    };
    let rep = parity::compute(&records, &[], &[]);
    let text = parity::render_with(&rep, &th);
    assert!(
        text.contains("per-step parity (#12301): 2 ok shadow cycles, 2 with a ledger trace"),
        "{text}"
    );
    assert!(
        text.contains("  B state dream: compared 2 / differed 0 / not compared 0; match 100.0%; not compared 0.0%; meets\n"),
        "{text}"
    );
    assert!(
        // #12301: a quiet A row prints as no alert evidence.
        text.contains("  A alerts dream: no alert evidence (under 120 compared), compared 0 / differed 0 / not compared 2; state evidence only, B state dream gates the step; no differed cycle\n"),
        "{text}"
    );
    assert!(
        text.contains("  A unattributed reminder: Rust rows 0 / live rows 0"),
        "{text}"
    );
    assert!(
        text.contains("  A alerts share_request: no alert evidence (under 120 compared), compared 0 / differed 0 / not compared 2; no gate evidence, not in the gate; no differed cycle\n"),
        "{text}"
    );
    // #12301: the overall line is a sum, not a verdict: no meets/below word.
    let overall = text
        .lines()
        .find(|l| l.starts_with("  overall (all rows): "))
        .unwrap_or_default();
    assert!(
        overall.ends_with("; see the step gate line for the verdict")
            && !overall.contains("meets")
            && !overall.contains("below"),
        "{text}"
    );
    let plain = parity::render_with(
        &parity::compute(&[record(T, Vec::new(), Vec::new())], &[], &[]),
        &th,
    );
    assert!(!plain.contains("per-step parity"), "{plain}");
    // One outcome of each kind lands in its own count.
    let mut r = Row::default();
    for o in [Outcome::Same, Outcome::Differs, Outcome::NotCompared] {
        r.add(o);
    }
    assert_eq!(r, row(2, 1, 1));
}
