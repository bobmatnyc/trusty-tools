//! Parity of the remaining W3d1 library parts with the frozen scripts (#12292).
//!
//! Every expected value was printed by Python 3 running `task_progress.py`,
//! `task_tokens.py`, `track_gh.py` and `il_timeline.py` on the synthetic
//! worlds in `tests/fixtures/tasks_track/w3d1b_*.json`. `sqlite3` comes from
//! the host and a test fails loudly when it is absent.

use std::path::Path;
use std::process::Command;

use serde_json::{Value, json};
use trusty_architect::FakeClock;
use trusty_architect::tasks::timeline::repo_datg_dirs;
use trusty_architect::tasks::track::dash_ctx::enc;
use trusty_architect::tasks::track::progress_run::{Sources, load_state, run};
use trusty_architect::tasks::track::shadow::ShadowRoot;
use trusty_architect::tasks::track::token_ledger::{TokenLedger, raw_total};
use trusty_architect::tasks::track::track_gh::{Status, write_status};

fn fixture(name: &str) -> Value {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/tasks_track")
        .join(name);
    serde_json::from_slice(&std::fs::read(p).expect("fixture")).expect("fixture json")
}

fn w(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, text).expect("write");
}

fn materialize(root: &Path, files: &Value) {
    for (rel, text) in files.as_object().expect("files") {
        w(&root.join(rel), text.as_str().expect("text"));
    }
}

#[test]
fn repo_datg_dirs_matches_python() {
    let f = fixture("w3d1b_repo_datg_dirs.json");
    let tmp = tempfile::tempdir().expect("tmp");
    let root = std::fs::canonicalize(tmp.path()).expect("realpath");
    materialize(&root, &f["files"]);
    let r = root.to_string_lossy().into_owned();
    let e = enc(&r);
    let got: serde_json::Map<String, Value> =
        repo_datg_dirs(&root.join("repos"), "-arch", Path::new("/il/datg"))
            .into_iter()
            .map(|(k, v)| {
                (
                    k.replace(&e, "<E>"),
                    json!(v.to_string_lossy().replace(&r, "<R>")),
                )
            })
            .collect();
    assert_eq!(Value::Object(got), f["expected"]);
}

#[test]
fn raw_total_matches_python() {
    let f = fixture("w3d1b_raw_total.json");
    let tmp = tempfile::tempdir().expect("tmp");
    materialize(tmp.path(), &f["files"]);
    for (key, session) in [("all", None), ("s1", Some("s1")), ("s2", Some("s2"))] {
        let (tot, turns) = raw_total(tmp.path(), session, None).expect("raw_total");
        assert_eq!(json!([tot, turns]), f["expected"][key], "{key}");
    }
    std::fs::write(
        tmp.path().join("p1/s2.jsonl"),
        "[1, {\"type\":\"assistant\",\"usage\":1}]\n",
    )
    .expect("w");
    assert!(
        raw_total(tmp.path(), Some("s2"), None).is_err(),
        "a non-object line raises, as the script does"
    );
}

#[test]
fn track_gh_status_matches_python() {
    let f = fixture("w3d1b_track_gh_status.json");
    let tmp = tempfile::tempdir().expect("tmp");
    let shadow = ShadowRoot::new(tmp.path());
    let errors = vec!["acme/x: boom \u{e9}".to_owned()];
    let st = Status {
        ts: 1_795_176_000.25,
        repos: 2,
        rows: 3,
        errors: &errors,
    };
    write_status(&shadow, &st).expect("write");
    let text = std::fs::read_to_string(shadow.track_gh_status()).expect("read");
    assert_eq!(text, f["status"].as_str().expect("status"));
    assert!(
        shadow
            .track_gh_status()
            .starts_with(tmp.path().join("shadow"))
    );
}

#[test]
fn track_gh_status_write_error_is_answered() {
    // #12292 item 5: the script dropped a failed write; the port answers it.
    let tmp = tempfile::tempdir().expect("tmp");
    let shadow = ShadowRoot::new(tmp.path());
    std::fs::create_dir_all(shadow.track_gh_status()).expect("a directory where the file goes");
    let st = Status {
        ts: 1.0,
        repos: 0,
        rows: 0,
        errors: &[],
    };
    assert!(write_status(&shadow, &st).is_err());
}

#[test]
fn token_save_failure_is_answered() {
    // #12292: `try_save_shadow` answers the failure; the stored offsets stay.
    let tmp = tempfile::tempdir().expect("tmp");
    let shadow = ShadowRoot::new(tmp.path());
    std::fs::write(tmp.path().join("shadow"), "a file where the dir goes").expect("w");
    let mut led = TokenLedger::new(tmp.path(), Some(shadow), Box::new(|| 1.0));
    let err = led.try_save_shadow(true).expect_err("the save fails");
    assert!(err.contains("shadow"), "{err}");
}

/// The progress world: the trial ledger seeded from the fixture state.
fn progress_world(root: &Path, f: &Value) -> (ShadowRoot, Sources) {
    materialize(root, &f["files"]);
    let shadow = ShadowRoot::new(root);
    let state = std::fs::read(root.join("il/.trusty-mpm/datg/state.json")).expect("state");
    w(
        &shadow.progress_il().join("state.json"),
        &String::from_utf8_lossy(&state),
    );
    w(
        &shadow.progress_state(),
        f["files"]["state/task-progress.json"].as_str().expect("st"),
    );
    let db = root.join("tasks.db");
    for q in f["sql"].as_array().expect("sql") {
        let ok = Command::new("sqlite3")
            .arg(&db)
            .arg(q.as_str().expect("q"))
            .status()
            .expect("the host sqlite3 is required");
        assert!(ok.success());
    }
    let src = Sources {
        repo: root.join("repo"),
        inbox: root.join("inbox"),
        il_log: root.join("il/.trusty-mpm/datg/log.jsonl"),
        tasks_db: db,
    };
    (shadow, src)
}

#[test]
fn progress_run_matches_python() {
    let f = fixture("w3d1b_progress.json");
    let x = &f["expected"];
    let now = f["now"].as_f64().expect("now");
    let tmp = tempfile::tempdir().expect("tmp");
    let (shadow, src) = progress_world(tmp.path(), &f);
    let res = run(&shadow, &src, None, false, &FakeClock::new(now), "").expect("run");
    let got: serde_json::Map<String, Value> = res
        .iter()
        .map(|(k, (o, n, c))| (k.clone(), json!([o, n, c])))
        .collect();
    assert_eq!(Value::Object(got), x["res"]);
    let saved = std::fs::read_to_string(shadow.progress_state()).expect("state");
    assert_eq!(
        saved,
        x["state"].as_str().expect("state"),
        "task-progress.json bytes"
    );
    let st: Value = serde_json::from_slice(
        &std::fs::read(shadow.progress_il().join("state.json")).expect("il"),
    )
    .expect("json");
    let pcts: serde_json::Map<String, Value> = st["tasks"]
        .as_array()
        .expect("tasks")
        .iter()
        .map(|t| {
            let at = t
                .get("progress_at")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty());
            (
                t["id"].as_str().expect("id").to_owned(),
                json!([t.get("pct"), at]),
            )
        })
        .collect();
    assert_eq!(Value::Object(pcts), x["pcts"], "the trial ledger's pulses");
    let dry = run(&shadow, &src, None, true, &FakeClock::new(now + 60.0), "").expect("dry");
    assert_eq!(
        json!(dry.len()),
        json!(x["dry_after"].as_object().expect("dry").len())
    );
    assert_eq!(
        std::fs::read_to_string(shadow.progress_state()).expect("state"),
        saved,
        "a dry run writes nothing"
    );
}

#[test]
fn progress_run_fails_closed_on_a_bad_source() {
    // #12292 item 5: the script read an unreadable tasks.db as no events and
    // still advanced last_run; the port stops before any write.
    let f = fixture("w3d1b_progress.json");
    let now = f["now"].as_f64().expect("now");
    let tmp = tempfile::tempdir().expect("tmp");
    let (shadow, src) = progress_world(tmp.path(), &f);
    std::fs::write(
        &src.tasks_db,
        "not a database at all, padded past the header size......",
    )
    .expect("w");
    let before = std::fs::read(shadow.progress_state()).expect("state");
    let il = std::fs::read(shadow.progress_il().join("state.json")).expect("il");
    let err = run(&shadow, &src, None, false, &FakeClock::new(now), "")
        .expect_err("a bad source fails the run");
    assert!(err.starts_with("OperationalError"), "{err}");
    assert_eq!(
        std::fs::read(shadow.progress_state()).expect("state"),
        before,
        "last_run did not move"
    );
    assert_eq!(
        std::fs::read(shadow.progress_il().join("state.json")).expect("il"),
        il,
        "no pulse"
    );
}

#[test]
fn progress_state_corrupt_fails_closed() {
    // #12292 item 5: the script reset a corrupt state (re-applying four days).
    let tmp = tempfile::tempdir().expect("tmp");
    let p = tmp.path().join("task-progress.json");
    assert_eq!(load_state(&p).expect("absent is empty").last_run, 0.0);
    std::fs::write(&p, "{not json").expect("w");
    assert!(
        load_state(&p)
            .expect_err("corrupt")
            .starts_with("ValueError")
    );
    std::fs::write(&p, "{\"seen\": {}}").expect("w");
    assert!(
        load_state(&p)
            .expect_err("no last_run")
            .starts_with("KeyError")
    );
}
