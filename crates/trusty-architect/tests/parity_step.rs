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
    LiveAlert {
        ts,
        key: ShadowAlert {
            session: String::new(),
            kind: kind.to_owned(),
        },
        fingerprint: Some("f".to_owned()),
    }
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

/// Live reads at the cycle's `now`: the state and Python's stamp.
fn reads(state: Value, overdue: &[&str]) -> LiveTrace {
    LiveTrace {
        now_ms: T * 1000,
        state: Some(map(state)),
        state_error: None,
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
    assert_eq!(
        attribute("session_exited"),
        Attribution::Step("exited_step")
    );
    assert_eq!(attribute("dream"), Attribution::Step("dream"));
    assert_eq!(attribute("band"), Attribution::Other);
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
    ];
    let mut no_keys = record(T + 120, Vec::new(), Vec::new());
    no_keys.alert_keys = None;
    let records = [
        record(T, rust0, Vec::new()),
        record(T + 60, Vec::new(), Vec::new()),
        no_keys,
    ];
    let rows = [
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
    let d = rep.alert_rows["dream"];
    assert_eq!((d.matched, d.rust_only, d.python_only), (1, 0, 1));
    assert_eq!(rep.unattributed["reminder"], (1, 1));
}

/// #12301 (Architect 20:23Z): a cycle with no live row is "not compared",
/// never compared or matched, for A, B and C.
#[test]
fn step_parity_cycle_without_a_live_row_is_not_compared() {
    let stale = LiveTrace {
        factory: Some(PyFactory {
            ts_ms: (T - 60) * 1000,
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
        text.contains("  A alerts dream: compared 0 / differed 0 / not compared 2; match n/a; not compared 100.0% (over 5%); below\n"),
        "{text}"
    );
    assert!(
        text.contains("  A unattributed reminder: Rust rows 0 / live rows 0"),
        "{text}"
    );
    assert!(text.contains("  overall: "), "{text}");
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
