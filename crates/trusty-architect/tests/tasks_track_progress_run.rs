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

/// Replays every case; `what` picks the checked outputs.
fn replay(check_writes: bool) {
    let g = golden();
    let now = g["now"].as_f64().expect("now");
    for case in g["cases"].as_array().expect("cases") {
        let name = case["name"].as_str().expect("name");
        let tmp = tempfile::tempdir().expect("tmp");
        let (shadow, inputs) = world(tmp.path(), &g, case);
        for (k, want) in case["runs"].as_array().expect("runs").iter().enumerate() {
            let at = format!("{name} run {k}");
            let dry = want["dry"] == json!(true);
            let args = RunArgs {
                dry,
                only: want["only"].as_str().map(str::to_owned),
                override_pm: want["override_pm"] == json!(true),
            };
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
/// non-object state, `only`, and an unreadable `tasks.db` (a 0 cursor saved).
#[test]
fn progress_run_goldens_replay_against_the_port() {
    replay(true);
}

/// #12294: `main`'s stdout and stderr lines for every case.
#[test]
fn progress_run_report_matches_main() {
    replay(false);
}
