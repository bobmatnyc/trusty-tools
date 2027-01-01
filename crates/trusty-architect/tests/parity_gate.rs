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
//! `parity` verb, and a cutover refused on a failing row. #12301 final
//! ruling: an A row under 120 compared is no alert evidence; the verdict
//! line names the steps on state evidence only and those with no gate
//! evidence, and a differed cycle fails any row, gated or not.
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
    ALERT_EVIDENCE_MIN, Evidence, NOT_COMPARED_FLAG_PCT, Row, gated, rows,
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

/// Moves the live factory stamp of the first `n` records ten minutes back:
/// another cycle's stamp, so both C rows are not compared.
fn stale_stamp(records: &mut [ShadowRecord], n: usize) {
    for r in records.iter_mut().take(n) {
        if let Some(f) = r
            .ledger
            .as_mut()
            .and_then(|t| t.live.as_mut())
            .and_then(|l| l.factory.as_mut())
        {
            f.ts_ms -= 600_000;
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
        core_activity: None,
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

/// One differed cycle in a B row fails the verdict and makes `parity` exit 1,
/// whatever its match rate; the same cycles without the difference exit 0.
/// #13660: named for the differed cycle, not the 80% it leaves.
#[test]
fn parity_verdict_fails_on_a_differed_step_cycle() -> TestResult {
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
        text.contains("step gate (#12301): FAIL, 1 of ")
            && text.contains(": B state dream; state evidence only"),
        "{text}"
    );
    assert!(
        text.contains("  B state dream: compared 5 / differed 1 / not compared 0; match 80.0%"),
        "{text}"
    );
    assert_eq!(exit_code(&records, &live, 5)?, 1);
    Ok(())
}

/// Moves the live state's mtime of the first `n` records ten minutes back:
/// another cycle's state, so every B row is not compared there.
fn stale_state(records: &mut [ShadowRecord], n: usize) {
    for r in records.iter_mut().take(n) {
        if let Some(l) = r.ledger.as_mut().and_then(|t| t.live.as_mut()) {
            l.state_mtime_ms = l.state_mtime_ms.map(|m| m - 600_000);
        }
    }
}

/// Proof that the gate calls `Row::meets`: a row with every cycle compared
/// (0% not compared) at 90% must fail. #12301: a differed cycle now fails
/// any row by itself, so the report half uses B rows with none differed,
/// 19 of 20 compared and 5.0% (not above 5%) not compared: only `meets()`
/// fails them, on 19 < 20 compared. If `Row::gate_ok` lost its `meets()`
/// call, both the row assertion and the report assertion below would go
/// red; cycles, alerts and wakes all pass, so nothing else can fail the
/// report. #13660: the name covers both halves.
#[test]
fn step_gate_fails_a_row_below_the_match_rate_or_min_compared() {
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
    stale_state(&mut records, 1);
    let rep = report(&records, &live);
    assert_only_steps_decide(&rep, &th(20));
    let dream = rep.steps.state["dream"];
    assert_eq!(
        (dream.compared, dream.differed, dream.not_compared),
        (19, 0, 1)
    );
    assert!(dream.not_compared_pct() <= NOT_COMPARED_FLAG_PCT);
    assert_eq!(
        rep.steps.failing(&th(20)),
        ["B state morning_brief", "B state dream", "B state exited"]
    );
    assert!(!rep.passes(&th(20)), "19 compared is below 20");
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

/// `n` passing cycles with `kind` quiet in the first 15.
fn quiet_in(kind: &str, n: i64) -> (Vec<ShadowRecord>, Vec<LiveAlert>) {
    let (mut records, mut live) = parity_pass::cycles(n);
    quiet(&mut records, &mut live, kind, 15);
    (records, live)
}

/// The `dream` A row of 40 cycles, quiet in the first 15: 25 compared, so
/// it is no alert evidence and `B state dream` gates the step.
fn quiet_dream() -> (Vec<ShadowRecord>, Vec<LiveAlert>) {
    quiet_in("dream", 40)
}

/// The steps with no A row, with their reasons, as the no gate evidence
/// list prints them (#12301).
const NO_ROW: [&str; 3] = ["reminder", "ctx_watch", "run_dashboard_updates"];

/// One step of the no gate evidence list with its reason.
fn no_gate(step: &str) -> String {
    match step {
        "reminder" => "reminder (alert kind reminder unattributed, no B row)".to_owned(),
        // #11826: ctxwatch is unattributed like the headline's exclusion.
        "ctx_watch" => "ctx_watch (alert kind ctxwatch unattributed, no B row)".to_owned(),
        "run_dashboard_updates" => "run_dashboard_updates (no alert kind, no B row)".to_owned(),
        s => format!("{s} (A row under 120 compared, no B row)"),
    }
}

/// `items` comma-joined, `none` when empty.
fn join(items: Vec<String>) -> String {
    if items.is_empty() {
        "none".to_owned()
    } else {
        items.join(", ")
    }
}

/// The two step lists as the verdict line prints them, at the line's end.
fn lists(state: &[&str], none: &[&str]) -> String {
    let state = join(
        state
            .iter()
            .map(|s| format!("{s} (A row under 120 compared)"))
            .collect(),
    );
    let none = join(none.iter().map(|s| no_gate(s)).collect());
    format!(
        "state evidence only (its B row gates the step): {state}; no gate evidence (not in the gate): {none}\n"
    )
}

/// #12301: on a passing report every A row has at least 120 compared, and
/// the no gate evidence list still names `reminder` (its kind is
/// unattributed) and `run_dashboard_updates` (no alert kind, no state key).
/// The exit code stays 0.
#[test]
fn gate_line_names_every_step_with_no_row_on_a_pass() -> TestResult {
    let (records, live) = parity_pass::cycles(130);
    let rep = report(&records, &live);
    assert_only_steps_decide(&rep, &th(20));
    let g = gated(&rep.steps, &th(20));
    assert!(
        g.iter().all(|g| g.evidence == Evidence::Gated),
        "every row is gated: {g:?}"
    );
    assert!(rep.passes(&th(20)));
    let text = parity::render_with(&rep, &th(20));
    assert!(
        text.contains("step gate (#12301): PASS") && text.contains(&lists(&[], &NO_ROW)),
        "{text}"
    );
    assert_eq!(exit_code(&records, &live, 20)?, 0);
    Ok(())
}

/// #12301 final ruling (1, 4): over 130 cycles every A row has at least 120
/// compared except the quiet `dream` (115), which `B state dream` gates. The
/// verdict passes, `parity` exits 0, and the line names `dream` on state
/// evidence only and the no-row steps (`NO_ROW`) with no gate evidence.
#[test]
fn gate_line_names_the_state_evidence_only_steps() -> TestResult {
    let (records, live) = quiet_in("dream", 130);
    let rep = report(&records, &live);
    assert_only_steps_decide(&rep, &th(20));
    let dream = rep.steps.alerts["dream"];
    assert_eq!(
        (dream.compared, dream.differed, dream.not_compared),
        (115, 0, 15)
    );
    assert!(dream.compared < ALERT_EVIDENCE_MIN);
    assert!(!dream.gate_ok(&th(20)), "the normal gate fails it");
    let g = gated(&rep.steps, &th(20));
    let row = g
        .iter()
        .find(|g| g.name == "A alerts dream")
        .map(|g| (g.ok, g.evidence));
    let state_only = Evidence::StateOnly {
        step: "dream",
        key: "dream",
    };
    assert_eq!(row, Some((true, state_only)));
    assert!(rep.passes(&th(20)));
    let text = parity::render_with(&rep, &th(20));
    let line = format!(
        "step gate (#12301): PASS, no compared cycle differed in any per-step row and every gated row has at least 20 compared, 95.0% equal and at most 5.0% not compared; {}",
        lists(&["dream"], &NO_ROW)
    );
    assert!(text.contains(&line), "{text}");
    assert!(
        text.contains("  A alerts dream: no alert evidence (under 120 compared), compared 115 / differed 0 / not compared 15; state evidence only, B state dream gates the step; no differed cycle\n"),
        "{text}"
    );
    assert_eq!(exit_code(&records, &live, 20)?, 0);
    Ok(())
}

/// #12301 final ruling (1, 4): the quiet `share_request` (115 compared) has
/// no B row, so it is out of the gate: the verdict passes, `parity` exits 0,
/// and the line names `share_request` with no gate evidence.
#[test]
fn gate_line_names_the_no_gate_evidence_steps() -> TestResult {
    let (records, live) = quiet_in("share_request", 130);
    let rep = report(&records, &live);
    assert_only_steps_decide(&rep, &th(20));
    let share = rep.steps.alerts["share_request"];
    assert_eq!(
        (share.compared, share.differed, share.not_compared),
        (115, 0, 15)
    );
    assert!(!share.gate_ok(&th(20)), "the normal gate fails it");
    assert_eq!(rep.steps.failing(&th(20)), Vec::<String>::new());
    assert!(rep.passes(&th(20)));
    let text = parity::render_with(&rep, &th(20));
    assert!(
        text.contains("step gate (#12301): PASS")
            // #11826 R3: ctx_watch is unattributed, so it is listed too.
            && text.contains(&lists(
                &[],
                &["share_request", "reminder", "ctx_watch", "run_dashboard_updates"]
            )),
        "{text}"
    );
    assert!(
        text.contains("  A alerts share_request: no alert evidence (under 120 compared), compared 115 / differed 0 / not compared 15; no gate evidence, not in the gate; no differed cycle\n"),
        "{text}"
    );
    assert_eq!(exit_code(&records, &live, 20)?, 0);
    Ok(())
}

/// #12301 final ruling (2, 5): one differed cycle in `share_request`, a
/// step out of the gate, fails the verdict and makes `parity` exit 1; the
/// line still names it with no gate evidence.
#[test]
fn differed_cycle_in_a_no_gate_evidence_step_fails_the_gate() -> TestResult {
    let (records, mut live) = quiet_in("share_request", 130);
    rust_only(&records, &mut live, "share_request", 20);
    let rep = report(&records, &live);
    assert_only_steps_decide(&rep, &th(20));
    let share = rep.steps.alerts["share_request"];
    assert_eq!((share.compared, share.differed), (115, 1));
    let g = gated(&rep.steps, &th(20));
    let row = g
        .iter()
        .find(|g| g.name == "A alerts share_request")
        .map(|g| (g.ok, g.evidence));
    let no_gate = Evidence::NoGate {
        step: "share_request",
    };
    assert_eq!(row, Some((false, no_gate)));
    assert_eq!(rep.steps.failing(&th(20)), ["A alerts share_request"]);
    assert!(!rep.passes(&th(20)));
    let text = parity::render_with(&rep, &th(20));
    assert!(
        text.contains("step gate (#12301): FAIL, 1 of 11 per-step rows fail")
            && text.contains(&format!(
                ": A alerts share_request; {}",
                lists(
                    &[],
                    &[
                        "share_request",
                        "reminder",
                        "ctx_watch",
                        "run_dashboard_updates"
                    ]
                )
            )),
        "{text}"
    );
    assert!(
        text.contains("  A alerts share_request: no alert evidence (under 120 compared), compared 115 / differed 1 / not compared 15; no gate evidence, not in the gate; a compared cycle differed; below\n"),
        "{text}"
    );
    assert_eq!(exit_code(&records, &live, 20)?, 1);
    Ok(())
}

/// #12301 (b): one differed cycle fails the no-alert-evidence `dream` row
/// though 24 of 25 (96%) meets the match rate and `B state dream` passes.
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
        text.contains("  A alerts dream: no alert evidence (under 120 compared), compared 25 / differed 1 / not compared 15; state evidence only, B state dream gates the step; a compared cycle differed; below\n"),
        "{text}"
    );
}

/// #12301 (c): a step on state evidence only fails when its B row fails;
/// the verdict line still lists the step on state evidence only.
#[test]
fn insufficient_alert_row_fails_with_a_failing_b_row() {
    let (mut records, live) = quiet_dream();
    differ_dream(&mut records, 3);
    let rep = report(&records, &live);
    assert_only_steps_decide(&rep, &th(20));
    assert_eq!(rep.steps.failing(&th(20)), ["B state dream"]);
    assert!(!rep.passes(&th(20)));
    let text = parity::render_with(&rep, &th(20));
    assert!(
        text.contains("  A alerts dream: no alert evidence (under 120 compared), compared 25 / differed 0 / not compared 15; state evidence only, B state dream gates the step; no differed cycle\n"),
        "{text}"
    );
    assert!(
        text.contains(": B state dream; state evidence only")
            && text.contains(&lists(
                &["morning_brief", "dream", "exited_step"],
                &[
                    "il_cron",
                    "share_request",
                    "reminder",
                    "ctx_watch",
                    "run_dashboard_updates",
                    "stale_tasks"
                ]
            )),
        "{text}"
    );
}

/// Four cycles against a minimum of five fail: every B and C row is below
/// five compared. The A rows (4 compared, no alert evidence, none differed)
/// fail nothing themselves; the verdict line names each in a list.
#[test]
fn parity_verdict_fails_with_fewer_than_min_cycles() {
    let (records, live) = parity_pass::cycles(4);
    let rep = report(&records, &live);
    assert_eq!(rep.cycles, 4);
    assert!(!rep.passes(&th(5)));
    let b_and_c: Vec<String> = rows(&rep.steps)
        .into_iter()
        .map(|(n, _)| n)
        .filter(|n| !n.starts_with("A alerts "))
        .collect();
    assert_eq!(b_and_c.len(), 5);
    assert_eq!(rep.steps.failing(&th(5)), b_and_c);
    let text = parity::render_with(&rep, &th(5));
    assert!(
        text.contains(&lists(
            &["morning_brief", "dream", "exited_step"],
            &[
                "il_cron",
                "share_request",
                "reminder",
                "ctx_watch",
                "run_dashboard_updates",
                "stale_tasks"
            ]
        )),
        "{text}"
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
    fn running_relays(&self) -> Result<Vec<u32>, String> {
        Ok(Vec::new())
    }
}

/// `cutover` refuses on the failing row, names it and both evidence lists
/// (#13660), and stops nothing.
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
    // #13660: the refusal carries the same two lists as a pass.
    assert!(
        matches!(e, SchedError::Cutover(ref m)
            if m.contains("; state evidence only (its B row gates the step): ")
                && m.contains("; no gate evidence (not in the gate): ")),
        "{e}"
    );
    assert!(ops.0.lock().map_err(|e| e.to_string())?.is_empty());
    assert_eq!(read_mode(&l)?, Mode::Shadow);
    assert!(!l.cutover_log().exists(), "a refusal logs nothing");
    Ok(())
}
