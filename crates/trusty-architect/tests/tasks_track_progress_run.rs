//! Parity of `task_progress.run` on the points rule with the frozen script (#12294 C1).
//!
//! Every expected value was recorded from `task_progress.py` at freeze
//! 2b2096bf06 by `tests/fixtures/tasks_track/gen_progress_run.py` into
//! `progress_run.json`: per case, a world (trial ledger, dashboard root,
//! `tasks.db`, state file) and a run sequence. `sqlite3` comes from the host
//! and a test fails loudly when it is absent.

use std::path::Path;
use std::process::Command;
use std::time::{Duration, UNIX_EPOCH};

use serde_json::{Value, json};
use trusty_architect::FakeClock;
use trusty_architect::tasks::track::progress_run::{Inputs, RunArgs, report, run};
use trusty_architect::tasks::track::shadow::ShadowRoot;

fn golden() -> Value {
    let p =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tasks_track/progress_run.json");
    serde_json::from_slice(&std::fs::read(p).expect("golden")).expect("golden json")
}

fn w(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, text).expect("write");
}

/// One case's world under `root`: the trial ledger, the dashboard root with
/// its `step_progress` mtime pinned, `tasks.db` and the state file.
fn world(root: &Path, g: &Value, case: &Value) -> (ShadowRoot, Inputs) {
    let shadow = ShadowRoot::new(root);
    w(
        &shadow.progress_il().join("state.json"),
        g["ledger"].as_str().expect("ledger"),
    );
    let dash = root.join("dash");
    for (rel, text) in g["dash"].as_object().expect("dash") {
        w(&dash.join(rel), text.as_str().expect("text"));
    }
    let mt = UNIX_EPOCH + Duration::from_secs(g["mt"].as_u64().expect("mt"));
    std::fs::File::open(dash.join("step_progress"))
        .and_then(|d| d.set_modified(mt))
        .expect("pin the step_progress mtime");
    let db = root.join("tasks.db");
    if case["broken_db"] == json!(true) {
        w(
            &db,
            "not a database at all, padded past the header size......",
        );
    } else {
        for q in g["sql"].as_array().expect("sql") {
            let ok = Command::new("sqlite3")
                .arg(&db)
                .arg(q.as_str().expect("q"))
                .status()
                .expect("the host sqlite3 is required");
            assert!(ok.success());
        }
    }
    if let Some(text) = case["state_file"].as_str() {
        w(&shadow.progress_state(), text);
    }
    let inputs = Inputs {
        tasks_db: db,
        dashboard_root: dash,
    };
    (shadow, inputs)
}

/// `[[id, pct, progress_at]]` of the trial ledger.
fn ledger_tasks(shadow: &ShadowRoot) -> Value {
    let st: Value = serde_json::from_slice(
        &std::fs::read(shadow.progress_il().join("state.json")).expect("ledger"),
    )
    .expect("ledger json");
    let rows: Vec<Value> = st["tasks"]
        .as_array()
        .expect("tasks")
        .iter()
        .map(|t| json!([t["id"], t.get("pct"), t.get("progress_at")]))
        .collect();
    Value::Array(rows)
}

/// Every file under `dir` with its bytes (the trial ledger's whole store).
fn files(dir: &Path, out: &mut Vec<(String, Vec<u8>)>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut ents: Vec<_> = rd.map(|e| e.expect("entry").path()).collect();
    ents.sort();
    for p in ents {
        if p.is_dir() {
            files(&p, out);
        } else {
            out.push((p.display().to_string(), std::fs::read(&p).expect("read")));
        }
    }
}

/// #12294 stated deviation: `run` on an unreadable `tasks.db` returns the
/// `tasks.db unreadable` error on one line and leaves the trial ledger and
/// the state file exactly as they were.
fn assert_fails_closed(shadow: &ShadowRoot, inputs: &Inputs, args: &RunArgs, now: f64, at: &str) {
    assert_refused(shadow, inputs, args, now, at, "tasks.db unreadable: ");
}

/// #12294: `run` returns an error that starts with `prefix`, on one line,
/// and leaves the trial ledger and the state file exactly as they were.
/// Returns the error text.
fn assert_refused(
    shadow: &ShadowRoot,
    inputs: &Inputs,
    args: &RunArgs,
    now: f64,
    at: &str,
    prefix: &str,
) -> String {
    let mut before = Vec::new();
    files(&shadow.progress_il(), &mut before);
    let state = std::fs::read(shadow.progress_state()).ok();
    let got = run(shadow, inputs, args, &FakeClock::new(now), "");
    let Err(e) = got else {
        panic!("{at}: the run must fail closed, got {got:?}");
    };
    let line = format!("task_progress: {e}\n");
    assert!(e.to_string().starts_with(prefix), "{at}: {line}");
    assert_eq!(line.lines().count(), 1, "{at}: one line: {line}");
    let mut after = Vec::new();
    files(&shadow.progress_il(), &mut after);
    assert_eq!(after, before, "{at}: no figure written");
    assert_eq!(
        std::fs::read(shadow.progress_state()).ok(),
        state,
        "{at}: no state saved"
    );
    e.to_string()
}

fn args_of(want: &Value) -> RunArgs {
    RunArgs {
        dry: want["dry"] == json!(true),
        only: want["only"].as_str().map(str::to_owned),
        override_pm: want["override_pm"] == json!(true),
    }
}

/// Replays every case; `what` picks the checked outputs. A case marked
/// `deviation` keeps the script's recorded runs as documentation; its runs
/// assert the port's fail-closed result instead.
fn replay(check_writes: bool) {
    let g = golden();
    let now = g["now"].as_f64().expect("now");
    for case in g["cases"].as_array().expect("cases") {
        let name = case["name"].as_str().expect("name");
        let tmp = tempfile::tempdir().expect("tmp");
        let (shadow, inputs) = world(tmp.path(), &g, case);
        if case.get("deviation").is_some() {
            assert_eq!(name, "unreadable-db", "the only stated deviation");
            for (k, want) in case["runs"].as_array().expect("runs").iter().enumerate() {
                let at = format!("{name} run {k} (deviation)");
                assert_fails_closed(&shadow, &inputs, &args_of(want), now, &at);
            }
            continue;
        }
        for (k, want) in case["runs"].as_array().expect("runs").iter().enumerate() {
            let at = format!("{name} run {k}");
            let dry = want["dry"] == json!(true);
            let args = args_of(want);
            assert_eq!(want["rc"], json!(0), "{at}: main exits 0");
            match run(&shadow, &inputs, &args, &FakeClock::new(now), "") {
                Ok(res) => {
                    assert_eq!(
                        report(&res, dry),
                        want["stdout"].as_str().expect("stdout"),
                        "{at}: stdout"
                    );
                    assert_eq!(want["stderr"], json!(""), "{at}: no stderr");
                    let got: serde_json::Map<String, Value> = res
                        .results
                        .iter()
                        .map(|(id, m)| {
                            let old: Value = serde_json::from_str(&m.old.dump()).expect("old");
                            let i = &m.info;
                            (
                                id.clone(),
                                json!([
                                    old,
                                    m.new,
                                    i.met,
                                    i.n,
                                    i.moving,
                                    i.met_points,
                                    i.last_activity
                                ]),
                            )
                        })
                        .collect();
                    let run_v = json!({"skipped": res.skipped, "results": got});
                    assert_eq!(run_v, want["run"], "{at}: (results, skipped)");
                }
                Err(e) => {
                    assert!(want["run"].is_null(), "{at}: the script did not raise: {e}");
                    assert_eq!(
                        format!("task_progress: {e}\n"),
                        want["stderr"].as_str().expect("stderr"),
                        "{at}: stderr"
                    );
                }
            }
            if check_writes {
                assert_eq!(ledger_tasks(&shadow), want["ledger"], "{at}: ledger");
                let state = std::fs::read_to_string(shadow.progress_state()).ok();
                assert_eq!(json!(state), want["state"], "{at}: state file bytes");
            }
        }
    }
}

/// #12294: decisions, ledger writes and state bytes of every case: no PM
/// figure, PM-held with and without override, skip on an unchanged cursor,
/// dry run, no points, unreadable and malformed ticks, missing, malformed and
/// non-object state, and `only`. The `unreadable-db` case is a stated
/// deviation: it asserts the port fails closed, not the script's 0 cursor.
#[test]
fn progress_run_goldens_replay_against_the_port() {
    replay(true);
}

/// #12294: `main`'s stdout and stderr lines for every case.
#[test]
fn progress_run_report_matches_main() {
    replay(false);
}

/// Breaks the trial `tasks.db` at the given path.
type Break = fn(&Path);

/// Runs `sqlite3 <db> <sql>`; the host `sqlite3` is required.
fn sql(db: &Path, q: &str) {
    let ok = Command::new("sqlite3")
        .arg(db)
        .arg(q)
        .status()
        .expect("the host sqlite3 is required");
    assert!(ok.success(), "sqlite3 {q}");
}

/// Why: #12294 stated deviation (Architect ruling): `task_progress` fails
/// closed when `tasks.db` cannot be read, where the script computed every
/// task with no events and saved a 0 cursor.
/// What: per broken database (corrupt, missing, zero bytes, no `events`
/// table) and per mode (full, dry, `only`): the error, the trial ledger
/// bytes and the state file unchanged; and a database whose `events` table
/// is empty still runs and saves a `0|` cursor.
/// Test: `progress_run_fails_closed_on_a_bad_source`.
#[test]
fn progress_run_fails_closed_on_a_bad_source() {
    let g = golden();
    let now = g["now"].as_f64().expect("now");
    let case = json!({"broken_db": false, "state_file": null});
    let breaks: [(&str, Break); 4] = [
        ("corrupt", |db| {
            w(
                db,
                "not a database at all, padded past the header size......",
            )
        }),
        ("missing", |db| std::fs::remove_file(db).expect("rm")),
        ("zero-bytes", |db| w(db, "")),
        ("no-events-table", |db| {
            std::fs::remove_file(db).expect("rm");
            sql(db, "CREATE TABLE other (x INTEGER);");
        }),
    ];
    let modes = [
        ("full", RunArgs::default()),
        (
            "dry",
            RunArgs {
                dry: true,
                ..RunArgs::default()
            },
        ),
        (
            "only",
            RunArgs {
                only: Some("aq-T0b".to_owned()),
                ..RunArgs::default()
            },
        ),
    ];
    for (bad, brk) in breaks {
        for (mode, args) in &modes {
            let tmp = tempfile::tempdir().expect("tmp");
            let (shadow, inputs) = world(tmp.path(), &g, &case);
            brk(&inputs.tasks_db);
            assert_fails_closed(&shadow, &inputs, args, now, &format!("{bad} {mode}"));
        }
    }
    // A database that reads and has no events is not an error.
    let tmp = tempfile::tempdir().expect("tmp");
    let (shadow, inputs) = world(tmp.path(), &g, &case);
    sql(&inputs.tasks_db, "DELETE FROM events;");
    let res = run(
        &shadow,
        &inputs,
        &RunArgs::default(),
        &FakeClock::new(now),
        "",
    )
    .expect("an empty events table runs");
    assert!(!res.skipped);
    let state = std::fs::read_to_string(shadow.progress_state()).expect("state saved");
    assert!(state.starts_with("{\"cursor\": \"0|"), "{state}");
}

/// Inserts one `events` row of `aq-T0b` (eid 8, kind `ci`) at `ts`.
fn add_event(db: &Path, ts: &str) {
    let q = format!(
        "INSERT INTO events (eid, ts, ingested, kind, real, task, msg_id, ref, src) VALUES (8, {ts}, 1.0, 'ci', 1, 'aq-T0b', '', 'run 1', 'test');"
    );
    sql(db, &q);
}

/// Why: #12294 C1 fix round: the script's `_iso` raises on an epoch outside
/// `datetime`'s years, so it writes no pulse and saves no cursor.
/// What: after a full run, an `aq-T0b` event at a millisecond `ts` (1.7e12)
/// or past chrono's range (9e12) leaves the figure at 95, so `progress_at`
/// would be that time: the run returns `ValueError` naming the value, writes
/// no ledger op and keeps the first run's cursor. The frozen script raises
/// `ValueError: year must be in 1..9999, not 55840` on the same input.
/// Test: `progress_run_fails_closed_on_an_out_of_range_event_ts`.
#[test]
fn progress_run_fails_closed_on_an_out_of_range_event_ts() {
    let g = golden();
    let now = g["now"].as_f64().expect("now");
    let case = json!({"broken_db": false, "state_file": null});
    let full = RunArgs::default();
    for (ts, shown) in [("1.7e12", "1700000000000.0"), ("9e12", "9000000000000.0")] {
        let tmp = tempfile::tempdir().expect("tmp");
        let (shadow, inputs) = world(tmp.path(), &g, &case);
        let first = run(&shadow, &inputs, &full, &FakeClock::new(now), "");
        assert!(first.is_ok(), "ts {ts}: first run: {first:?}");
        add_event(&inputs.tasks_db, ts);
        let at = format!("ts {ts}");
        let e = assert_refused(&shadow, &inputs, &full, now, &at, "ValueError: ");
        assert!(e.contains(shown), "{at}: names the value: {e}");
    }
}

/// Why: #12294 C1 fix round: a value holding a newline split its row in the
/// `sqlite3` output and the port dropped the row, so it wrote a lower figure.
/// What: both `commit` refs of `aq-T0b` end in a newline. The full run prints
/// the lines, writes the ledger and saves the state the frozen script
/// recorded for the unchanged world (`missing-state`); the script gives the
/// same figures with the newline (met 3/3, 95 for `aq-T0b`).
/// Test: `progress_run_counts_an_event_value_with_a_newline`.
#[test]
fn progress_run_counts_an_event_value_with_a_newline() {
    let g = golden();
    let now = g["now"].as_f64().expect("now");
    let case = json!({"broken_db": false, "state_file": null});
    let want = &g["cases"][0]["runs"][0];
    assert_eq!(g["cases"][0]["name"], json!("missing-state"));
    let tmp = tempfile::tempdir().expect("tmp");
    let (shadow, inputs) = world(tmp.path(), &g, &case);
    sql(
        &inputs.tasks_db,
        "UPDATE events SET ref = ref || char(10) WHERE kind = 'commit';",
    );
    let full = RunArgs::default();
    let got = run(&shadow, &inputs, &full, &FakeClock::new(now), "");
    let Ok(res) = got else {
        panic!("the run must succeed, got {got:?}");
    };
    let i = &res.results["aq-T0b"];
    assert_eq!((i.info.met, i.info.n, i.new), (3, 3, 95));
    let stdout = want["stdout"].as_str().expect("stdout");
    assert_eq!(report(&res, false), stdout, "stdout");
    assert_eq!(ledger_tasks(&shadow), want["ledger"], "ledger");
    let state = std::fs::read_to_string(shadow.progress_state()).ok();
    assert_eq!(json!(state), want["state"], "state file bytes");
}

/// Why: #12294 C1 fix round: an events `ts` that is not a number made the
/// port drop the row and write a figure; the script raises `TypeError` when
/// it compares that `ts`.
/// What: `aq-T0b`'s commit row 3 gets a text `ts` (one also holding a
/// newline, which splits its output line). Per mode (full, dry, `only`) the
/// run fails with `tasks.db unreadable: events row 3 ...`, writes no ledger
/// op and leaves the saved cursor as it was.
/// Test: `progress_run_fails_closed_on_a_non_numeric_event_ts`.
#[test]
fn progress_run_fails_closed_on_a_non_numeric_event_ts() {
    let g = golden();
    let now = g["now"].as_f64().expect("now");
    let case = json!({"broken_db": false, "state_file": STALE_STATE});
    let modes = [
        ("full", RunArgs::default()),
        (
            "dry",
            RunArgs {
                dry: true,
                ..RunArgs::default()
            },
        ),
        (
            "only",
            RunArgs {
                only: Some("aq-T0b".to_owned()),
                ..RunArgs::default()
            },
        ),
    ];
    for ts in ["'later'", "'la' || char(10) || 'ter'"] {
        for (mode, args) in &modes {
            let tmp = tempfile::tempdir().expect("tmp");
            let (shadow, inputs) = world(tmp.path(), &g, &case);
            let q = format!("UPDATE events SET ts = {ts} WHERE eid = 3;");
            sql(&inputs.tasks_db, &q);
            let at = format!("ts {ts} {mode}");
            let want = "tasks.db unreadable: events row 3";
            assert_refused(&shadow, &inputs, args, now, &at, want);
        }
    }
}

/// A saved state whose cursor no run computes: a full run goes on, and an
/// unchanged file shows the cursor was not saved.
const STALE_STATE: &str = r#"{"cursor": "0|0|stale", "last_run": 1.0}"#;

/// Why: #12294 C1 fix round: the port turned a non-string tick note into
/// text and counted the point as met; the script's `EVIDENCE_RE.search`
/// raises `TypeError` on it and writes nothing.
/// What: `aq-T5g`'s step 1 is done with the note `1234567` (an int). Per mode
/// (full, dry, `only`) the run fails with the script's `TypeError` line,
/// writes no ledger op and leaves the saved cursor as it was.
/// Test: `progress_run_fails_closed_on_a_non_string_tick_note`.
#[test]
fn progress_run_fails_closed_on_a_non_string_tick_note() {
    let g = golden();
    let now = g["now"].as_f64().expect("now");
    let case = json!({"broken_db": false, "state_file": STALE_STATE});
    let modes = [
        ("full", RunArgs::default()),
        (
            "dry",
            RunArgs {
                dry: true,
                ..RunArgs::default()
            },
        ),
        (
            "only",
            RunArgs {
                only: Some("aq-T5g".to_owned()),
                ..RunArgs::default()
            },
        ),
    ];
    let doc = r#"{"steps":{"1":{"done":true,"note":1234567}}}"#;
    let want = "TypeError: expected string or bytes-like object, got 'int'";
    for (mode, args) in &modes {
        let tmp = tempfile::tempdir().expect("tmp");
        let (shadow, inputs) = world(tmp.path(), &g, &case);
        w(&inputs.dashboard_root.join("step_progress/i5.json"), doc);
        let e = assert_refused(&shadow, &inputs, args, now, mode, want);
        assert_eq!(e, want, "{mode}: the script's line");
    }
}
