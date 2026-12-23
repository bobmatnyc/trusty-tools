//! Parity of the remaining W3d1 library parts with the frozen scripts (#12292).
//!
//! Every expected value was printed by Python 3 running
//! `task_tokens.py`, `track_gh.py` and `il_timeline.py` on the synthetic
//! worlds in `tests/fixtures/tasks_track/w3d1b_*.json`. `sqlite3` comes from
//! the host and a test fails loudly when it is absent.

use std::path::Path;

use serde_json::{Value, json};
use trusty_architect::tasks::timeline::repo_datg_dirs;
use trusty_architect::tasks::track::dash_ctx::enc;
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

/// `enc` is Claude Code's directory name: every character outside `[A-Za-z0-9]` is `-`.
// #12910: `_` too; the old `[/.]` form kept it.
#[test]
fn enc_turns_every_non_alphanumeric_into_a_dash() {
    assert_eq!(
        enc("/nonexistent-12910/a_b.c d"),
        "-nonexistent-12910-a-b-c-d"
    );
}
