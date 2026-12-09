//! #12294 ruling (Architect 12:14Z): ctx-watch fails closed on a debounce
//! state that exists but does not load.
//!
//! The world is the golden's `state-malformed-reads-empty` case (an S2
//! session at 360k) with the state file replaced per test. A state that
//! does not load must not be overwritten, must withhold S2/S4 and must exit
//! 1 with one error line; a missing state still starts as `{}` and is
//! written.

use std::path::{Path, PathBuf};

use serde_json::Value;
use trusty_architect::SystemClock;
use trusty_architect::ctxwatch::cli::{Deps, run};

const STATE: &str = "inbox/ctx-watch-state.json";

fn case() -> Value {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ctxwatch/golden.json");
    let g: Value =
        serde_json::from_str(&std::fs::read_to_string(p).expect("golden")).expect("json");
    let mut c = g["cases"]
        .as_array()
        .expect("cases")
        .iter()
        .find(|c| c["name"] == "state-malformed-reads-empty")
        .expect("case")
        .clone();
    c["env"] = g["env"].clone();
    c
}

/// Writes the case's files except the state under a fresh dir.
fn world(c: &Value) -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().expect("tempdir");
    let w = dir
        .path()
        .canonicalize()
        .expect("canonical")
        .to_string_lossy()
        .into_owned();
    for (rel, text) in c["files"].as_object().expect("files") {
        if rel == STATE {
            continue;
        }
        let p = PathBuf::from(format!("{w}/{rel}"));
        std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        std::fs::write(&p, text.as_str().expect("text").replace("<W>", &w)).expect("write");
    }
    std::fs::create_dir_all(format!("{w}/inbox")).expect("inbox");
    (dir, w)
}

fn run_in(c: &Value, w: &str) -> trusty_architect::spec_drift::Outcome {
    let env: Vec<(String, String)> = c["env"]
        .as_object()
        .expect("env")
        .iter()
        .map(|(k, v)| (k.clone(), v.as_str().expect("v").replace("<W>", w)))
        .collect();
    let lookup = |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let home = PathBuf::from(w);
    let deps = Deps {
        clock: &SystemClock,
        env: &lookup,
        checkout: None,
        home: &home,
        alive: &trusty_architect::ctxwatch::cli::live_pid,
    };
    run(&["--now".into(), "2026-10-17T06:00:00Z".into()], &deps)
}

/// Why: the #12294 ruling: a re-fire of every alert is a pileup, so a state
/// that exists but does not load must never be read as `{}` and rewritten.
/// What: bad JSON, a JSON list, and a directory at the state path (EISDIR)
/// each exit 1 with one `ctx-watch: error: debounce state` line, print no
/// S2, leave the path's bytes (or directory) unchanged and leave no `.tmp`.
/// Test: this test.
#[test]
fn a_corrupt_debounce_state_fails_closed() {
    let c = case();
    for (what, bytes) in [
        ("bad json", Some("{oops")),
        ("a list", Some("[1, 2]")),
        ("a directory", None),
    ] {
        let (_d, w) = world(&c);
        let state = PathBuf::from(format!("{w}/{STATE}"));
        match bytes {
            Some(b) => std::fs::write(&state, b).expect("state"),
            None => std::fs::create_dir(&state).expect("dir"),
        }
        let out = run_in(&c, &w);
        assert_eq!(out.code, 1, "{what}: {}", out.stderr);
        assert!(!out.stdout.contains("\"S2\""), "{what}: {}", out.stdout);
        let errors: Vec<&str> = out
            .stderr
            .lines()
            .filter(|l| l.starts_with("ctx-watch: error: debounce state "))
            .collect();
        assert_eq!(errors.len(), 1, "{what}: {}", out.stderr);
        assert!(
            errors[0].ends_with(": not written, S2/S4 withheld"),
            "{what}: {}",
            errors[0]
        );
        match bytes {
            Some(b) => assert_eq!(std::fs::read_to_string(&state).expect("read"), b, "{what}"),
            None => assert!(state.is_dir(), "{what}"),
        }
        assert!(!Path::new(&format!("{w}/{STATE}.tmp")).exists(), "{what}");
        let proxy = std::fs::read_to_string(format!("{w}/usage/ctx-proxy.jsonl")).expect("proxy");
        assert!(proxy.contains(r#""fired": []"#), "{what}: {proxy}");
    }
}

/// Why: the ruling keeps the first-run behaviour: no state file is `{}`.
/// What: with no state file the S2 candidate prints, exit 0, and the state
/// is written holding the S2 debounce stamp.
/// Test: this test.
#[test]
fn a_missing_debounce_state_starts_empty_and_is_written() {
    let c = case();
    let (_d, w) = world(&c);
    let out = run_in(&c, &w);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(out.stdout.contains(r#""signal": "S2""#), "{}", out.stdout);
    assert!(!out.stderr.contains("ctx-watch: error:"), "{}", out.stderr);
    assert_eq!(
        std::fs::read_to_string(format!("{w}/{STATE}")).expect("state"),
        r#"{"s2_last": {"tm-x": 1792216800.0}}"#
    );
}

/// Why: #12433 (bundled #10571): ctx-watch writes its debounce state in the
/// poller's inbox, `ARCHITECT_INBOX_DIR`, before `SUPERVISOR_INBOX_DIR`.
/// What: with both set, the state lands under `ARCHITECT_INBOX_DIR` and the
/// `SUPERVISOR_INBOX_DIR` folder gets none; an empty `ARCHITECT_INBOX_DIR`
/// counts as unset.
/// Test: this test.
#[test]
fn architect_inbox_dir_outranks_supervisor_inbox_dir() {
    let mut c = case();
    c["env"]["ARCHITECT_INBOX_DIR"] = Value::from("<W>/ainbox");
    let (_dir, w) = world(&c);
    std::fs::create_dir_all(format!("{w}/ainbox")).expect("ainbox");
    let out = run_in(&c, &w);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(Path::new(&format!("{w}/ainbox/ctx-watch-state.json")).is_file());
    assert!(!Path::new(&format!("{w}/{STATE}")).exists());
    c["env"]["ARCHITECT_INBOX_DIR"] = Value::from("");
    let (_dir, w) = world(&c);
    let out = run_in(&c, &w);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(Path::new(&format!("{w}/{STATE}")).is_file());
}
