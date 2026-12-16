//! #12301 wire-3e: the per-step rows in the parity verdict, the `parity`
//! exit code and the cutover gate.
//!
//! Why: the Architect ruled that the verdict takes the per-step section into
//! account by default: a row below the thresholds, or with more than 5% of
//! its cycles not compared, fails it, and `cutover` uses the same verdict.
//! No error path may produce a pass.
//! What: `parity::compute` over `parity_pass` cycles that pass every row,
//! then each failure branch alone (one row below the match rate, one row over
//! 5% not compared, too few cycles, no ledger trace), the exit code of the
//! `parity` verb, and a cutover refused on a failing row. A quiet A row on
//! insufficient alert evidence passes with a passing B row, and fails on one
//! differed cycle or without a passing B row.
//! Test: this file.

mod sched_support;

use std::sync::Mutex;

use sched_support::parity_pass::{self, INTERVAL, START};
use sched_support::{FakeRunner, layout};
use serde_json::{Value, json};
use trusty_architect::FakeClock;
use trusty_architect::sched::SchedError;
use trusty_architect::sched::cli::{Deps, execute};
use trusty_architect::sched::cutover::{Mode, Ops, Thresholds, cutover, read_mode};
use trusty_architect::sched::parity::{self, LiveAlert, Report};
use trusty_architect::sched::parity_step::{
    ALERT_EVIDENCE_MIN, NOT_COMPARED_FLAG_PCT, Row, gated, rows,
};
use trusty_architect::sched::shadow::ShadowRecord;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn th(min_cycles: u64) -> Thresholds {
    Thresholds {
        since_s: 86_400,
        min_cycles,
        min_match_pct: 95.0,
        force: false,
    }
}

fn report(records: &[ShadowRecord], live: &[LiveAlert]) -> Report {
    parity::compute(records, live, &[])
}

/// Sets `key` of the Rust state in `r`'s ledger trace to `v`.
fn rust_state(r: &mut ShadowRecord, key: &str, v: Value) {
    if let Some(s) = r.ledger.as_mut().and_then(|t| t.state.as_mut()) {
        s.insert(key.to_owned(), v);
    }
}

/// Makes the dream key differ in the first `n` records.
fn differ_dream(records: &mut [ShadowRecord], n: usize) {
    for r in records.iter_mut().take(n) {
        rust_state(r, "dream", json!({"last": "2026-11-20"}));
    }
}

/// Moves Python's factory stamp of the first `n` records a minute back:
/// another cycle's stamp, so both C rows are not compared.
fn stale_stamp(records: &mut [ShadowRecord], n: usize) {
    for r in records.iter_mut().take(n) {
        if let Some(f) = r
            .ledger
            .as_mut()
            .and_then(|t| t.live.as_mut())
            .and_then(|l| l.factory.as_mut())
        {
            f.ts_ms -= 60_000;
        }
    }
}

/// Alert parity, wake parity and the cycle count all pass, so only the step
/// rows can fail the verdict.
fn assert_only_steps_decide(rep: &Report, th: &Thresholds) {
    assert!(rep.cycles >= th.min_cycles, "cycles {}", rep.cycles);
    assert!(rep.alert_pct() >= th.min_match_pct, "{:?}", rep.alerts);
    assert!(rep.wake_pct() >= th.min_match_pct, "{:?}", rep.wakes);
    assert!(rep.alerts.matched > 0, "the fixture compares alerts");
}

/// The fixture passes every row; the other tests change one thing each.
#[test]
fn parity_fixture_passes_every_row() {
    let (records, live) = parity_pass::cycles(5);
    let rep = report(&records, &live);
    assert_only_steps_decide(&rep, &th(5));
    assert_eq!(rep.steps.failing(&th(5)), Vec::<String>::new());
    assert!(rep.passes(&th(5)));
    let text = parity::render_with(&rep, &th(5));
    assert!(text.contains("verdict: PASS"), "{text}");
    assert!(text.contains("step gate (#12301): PASS"), "{text}");
}

/// `parity` exit code for `records` and `live` written to a temp root.
fn exit_code(records: &[ShadowRecord], live: &[LiveAlert], min_cycles: u64) -> TestResult<i32> {
    let dir = tempfile::tempdir()?;
    let l = layout(dir.path());
    parity_pass::write(&l, records, live)?;
    let now = START + records.len() as i64 * INTERVAL;
    let clock = FakeClock::new(now as f64);
    let deps = Deps {
        clock: &clock,
        runner: FakeRunner::new(),
        ops: None,
        env: Vec::new(),
        home: dir.path().to_owned(),
        cwd: dir.path().to_owned(),
        scratch: dir.path().join("scratch"),
    };
    let argv: Vec<String> = [
        "parity",
        "--root",
        &dir.path().display().to_string(),
        "--since",
        "1d",
        "--min-cycles",
        &min_cycles.to_string(),
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    Ok(execute(&argv, &deps)?.code)
}

/// One B row at 80% (4 of 5) fails the verdict and makes `parity` exit 1;
/// the same cycles without the difference exit 0.
#[test]
fn parity_verdict_fails_on_a_step_row_below_threshold() -> TestResult {
    let (mut records, live) = parity_pass::cycles(5);
    assert_eq!(exit_code(&records, &live, 5)?, 0, "the fixture passes");
    differ_dream(&mut records, 1);
    let rep = report(&records, &live);
    assert_only_steps_decide(&rep, &th(5));
    assert_eq!(rep.steps.failing(&th(5)), ["B state dream"]);
    assert!(!rep.passes(&th(5)));
    let text = parity::render_with(&rep, &th(5));
    assert!(text.contains("verdict: FAIL"), "{text}");
    assert!(
        text.contains("step gate (#12301): FAIL, 1 of ") && text.contains(": B state dream\n"),
        "{text}"
    );
    assert!(
        text.contains("  B state dream: compared 5 / differed 1 / not compared 0; match 80.0%"),
        "{text}"
    );
    assert_eq!(exit_code(&records, &live, 5)?, 1);
    Ok(())
}

/// Proof that the gate calls `Row::meets`: a row with every cycle compared
/// (0% not compared) at 90% must fail. If `Row::gate_ok` lost its
/// `meets()` call, the not-compared check alone would pass this row, and
/// both the row assertion and the report assertion below would go red;
/// cycles, alerts and wakes all pass, so nothing else can fail the report.
#[test]
fn step_gate_fails_a_fully_compared_row_below_the_match_rate() {
    let row = Row {
        compared: 120,
        differed: 12,
        not_compared: 0,
    };
    assert!(
        row.not_compared_pct() <= NOT_COMPARED_FLAG_PCT,
        "the share check passes"
    );
    assert!(!row.meets(&Thresholds::default()));
    assert!(!row.gate_ok(&Thresholds::default()), "90% fails at 95%");
    let (mut records, live) = parity_pass::cycles(20);
    differ_dream(&mut records, 2);
    let rep = report(&records, &live);
    assert_only_steps_decide(&rep, &th(20));
    let dream = rep.steps.state["dream"];
    assert_eq!((dream.compared, dream.not_compared), (20, 0));
    assert!(!rep.passes(&th(20)), "a 90% row fails the verdict");
}

/// Three of 40 cycles with another cycle's Python stamp leave both C rows
/// 7.5% not compared: each row still meets the match rate over 37 compared,
/// and the verdict fails on the not-compared share alone. Two of 40 (5.0%,
/// not above the flag) pass.
#[test]
fn parity_verdict_fails_when_a_row_is_over_five_percent_not_compared() {
    let (mut records, live) = parity_pass::cycles(40);
    stale_stamp(&mut records, 3);
    let rep = report(&records, &live);
    assert_only_steps_decide(&rep, &th(20));
    for r in [rep.steps.tap_alert, rep.steps.tap_sessions] {
        assert_eq!(r.not_compared, 3);
        assert!(r.meets(&th(20)), "{r:?}");
        assert!(r.not_compared_pct() > NOT_COMPARED_FLAG_PCT);
    }
    let names = rep.steps.failing(&th(20));
    assert_eq!(names.len(), 2, "{names:?}");
    assert!(names.iter().all(|n| n.starts_with("C tap ")), "{names:?}");
    assert!(!rep.passes(&th(20)));
    let (mut edge, live) = parity_pass::cycles(40);
    stale_stamp(&mut edge, 2);
    assert!(report(&edge, &live).passes(&th(20)), "5.0% is not above 5%");
}

/// Makes `kind` quiet in the first `n` records: no alert on either side, so
/// the step's A row is not compared there.
fn quiet(records: &mut [ShadowRecord], live: &mut Vec<LiveAlert>, kind: &str, n: usize) {
    let mut slots = Vec::new();
    for r in records.iter_mut().take(n) {
        if let Some(keys) = r.alert_keys.as_mut() {
            keys.retain(|k| k.kind != kind);
        }
        r.alerts.retain(|a| a.kind != kind);
        slots.push(r.slot);
    }
    live.retain(|a| {
        a.key.kind != kind || !slots.iter().any(|s| (*s..*s + INTERVAL).contains(&a.ts))
    });
}

/// Drops the live `kind` row of record `i`: that cycle is Rust-only.
fn rust_only(records: &[ShadowRecord], live: &mut Vec<LiveAlert>, kind: &str, i: usize) {
    let s = records[i].slot;
    live.retain(|a| a.key.kind != kind || !(s..s + INTERVAL).contains(&a.ts));
}

/// The `dream` A row of 40 cycles, quiet in the first 15: 25 compared,
/// 37.5% not compared, so it has insufficient alert evidence.
fn quiet_dream() -> (Vec<ShadowRecord>, Vec<LiveAlert>) {
    let (mut records, mut live) = parity_pass::cycles(40);
    quiet(&mut records, &mut live, "dream", 15);
    (records, live)
}

/// #12301: the lift works. The quiet `dream` row fails the normal gate on
/// its not-compared share, yet passes as insufficient alert evidence with no
/// differed cycle and a passing `B state dream`; the verdict passes.
#[test]
fn insufficient_alert_row_passes_with_a_passing_b_row() {
    let (records, live) = quiet_dream();
    let rep = report(&records, &live);
    assert_only_steps_decide(&rep, &th(20));
    let dream = rep.steps.alerts["dream"];
    assert_eq!(
        (dream.compared, dream.differed, dream.not_compared),
        (25, 0, 15)
    );
    assert!(dream.compared < ALERT_EVIDENCE_MIN);
    assert!(!dream.gate_ok(&th(20)), "the normal gate fails it");
    let g = gated(&rep.steps, &th(20));
    let row = g
        .iter()
        .find(|g| g.name == "A alerts dream")
        .map(|g| (g.ok, g.insufficient.clone()));
    assert_eq!(row, Some((true, Some("B state dream meets".to_owned()))));
    assert_eq!(rep.steps.failing(&th(20)), Vec::<String>::new());
    assert!(rep.passes(&th(20)));
    let text = parity::render_with(&rep, &th(20));
    assert!(
        text.contains("  A alerts dream: insufficient alert evidence, compared 25 / differed 0 / not compared 15; B state dream meets; meets\n"),
        "{text}"
    );
    assert!(
        text.contains("step gate (#12301): PASS")
            && text.contains("except 1 A rows on insufficient alert evidence"),
        "{text}"
    );
}

/// #12301 (b): one differed cycle fails an insufficient row though 24 of 25
/// (96%) meets the match rate and `B state dream` passes.
#[test]
fn insufficient_alert_row_fails_on_one_differed_cycle() {
    let (records, mut live) = quiet_dream();
    rust_only(&records, &mut live, "dream", 20);
    let rep = report(&records, &live);
    assert_only_steps_decide(&rep, &th(20));
    let dream = rep.steps.alerts["dream"];
    assert_eq!((dream.compared, dream.differed), (25, 1));
    assert!(dream.meets(&th(20)), "96% meets the match rate");
    assert_eq!(rep.steps.failing(&th(20)), ["A alerts dream"]);
    assert!(!rep.passes(&th(20)));
    let text = parity::render_with(&rep, &th(20));
    assert!(
        text.contains("  A alerts dream: insufficient alert evidence, compared 25 / differed 1 / not compared 15; a compared cycle differed; below\n"),
        "{text}"
    );
}

/// #12301 (c): an insufficient row fails when its step's B row fails, and a
/// step with no B row (`share_request`) fails whenever it is insufficient.
#[test]
fn insufficient_alert_row_fails_without_a_passing_b_row() {
    let (mut records, mut live) = quiet_dream();
    quiet(&mut records, &mut live, "share_request", 15);
    differ_dream(&mut records, 3);
    let rep = report(&records, &live);
    assert_only_steps_decide(&rep, &th(20));
    assert_eq!(
        rep.steps.failing(&th(20)),
        ["A alerts share_request", "A alerts dream", "B state dream"]
    );
    assert!(!rep.passes(&th(20)));
    let text = parity::render_with(&rep, &th(20));
    assert!(
        text.contains("  A alerts dream: insufficient alert evidence, compared 25 / differed 0 / not compared 15; B state dream below; below\n"),
        "{text}"
    );
    assert!(
        text.contains("  A alerts share_request: insufficient alert evidence, compared 25 / differed 0 / not compared 15; no B state row for this step; below\n"),
        "{text}"
    );
}

/// Four cycles against a minimum of five fail, every row included.
#[test]
fn parity_verdict_fails_with_fewer_than_min_cycles() {
    let (records, live) = parity_pass::cycles(4);
    let rep = report(&records, &live);
    assert_eq!(rep.cycles, 4);
    assert!(!rep.passes(&th(5)));
    assert_eq!(
        rep.steps.failing(&th(5)).len(),
        rows(&rep.steps).len(),
        "4 compared is below 5 for every row"
    );
    assert!(rep.passes(&th(4)), "the same cycles pass at four");
}

/// Records without a ledger trace compare no step row: the verdict fails
/// though alerts and wakes match, and the output says why without printing
/// the per-step section.
#[test]
fn parity_verdict_fails_when_no_cycle_carries_a_ledger_trace() {
    let (mut records, live) = parity_pass::cycles(5);
    for r in &mut records {
        r.ledger = None;
    }
    let rep = report(&records, &live);
    assert_only_steps_decide(&rep, &th(5));
    assert_eq!(rep.steps.traced, 0);
    assert!(!rep.passes(&th(5)));
    let text = parity::render_with(&rep, &th(5));
    assert!(text.contains("step gate (#12301): FAIL"), "{text}");
    assert!(!text.contains("per-step parity"), "{text}");
}

#[derive(Default)]
struct Calls(Mutex<Vec<&'static str>>);

impl Ops for Calls {
    fn stop_supervisor(&self) -> Result<String, String> {
        self.0.lock().map_err(|e| e.to_string())?.push("stop");
        Ok("stopped".into())
    }
    fn start_supervisor(&self) -> Result<String, String> {
        self.0.lock().map_err(|e| e.to_string())?.push("start");
        Ok("started".into())
    }
}

/// `cutover` refuses on the failing row, names it, and stops nothing.
#[test]
fn cutover_refuses_a_failing_step_row() -> TestResult {
    let dir = tempfile::tempdir()?;
    let l = layout(dir.path());
    let (mut records, live) = parity_pass::cycles(5);
    differ_dream(&mut records, 1);
    parity_pass::write(&l, &records, &live)?;
    let now = START + 5 * INTERVAL;
    let ops = Calls::default();
    let e = cutover(&l, &ops, &th(5), now)
        .err()
        .ok_or("cutover passed")?;
    assert!(
        matches!(e, SchedError::Cutover(ref m)
            if m.contains("parity below") && m.contains("per-step rows failing: B state dream")),
        "{e}"
    );
    assert!(ops.0.lock().map_err(|e| e.to_string())?.is_empty());
    assert_eq!(read_mode(&l)?, Mode::Shadow);
    assert!(!l.cutover_log().exists(), "a refusal logs nothing");
    Ok(())
}
