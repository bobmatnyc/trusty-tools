//! #12284 stretch (carried in #12289): `build/waits.rs` edge cases against
//! `build_waits.py` at the P2 freeze (`0fbbc81eed`).
//!
//! `fixtures/build/pipeline/mk_input.py` writes `waits.input.json` (repo
//! `org-c/gamma`, one PR per case); `fixtures/build/gen.py` ran the frozen
//! `build_pipeline.pipeline` on it into `waits.expected.json`. The cases:
//! the level thresholds at AMBER_S - 1, AMBER_S, RED_S - 1 and RED_S; each
//! failing conclusion and the status states FAILURE and ERROR; the
//! name / context / `check` fallbacks and the three-name cap; a pending
//! status context; unfinished checks with the `+N` suffix; Critic vs Review.

use std::path::{Path, PathBuf};

use serde_json::Value;
use trusty_architect::build::{BuildRig, pipeline_json};

fn pipeline_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/build/pipeline")
}

fn read(name: &str) -> String {
    let p = pipeline_dir().join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

/// The neutral owner label and runner names the goldens were written with.
fn rig() -> BuildRig {
    BuildRig {
        owner_label: "Owner".into(),
        runner_host: "GATE".into(),
        runner_match: "evo".into(),
    }
}

fn port() -> Value {
    let got = pipeline_json(&read("waits.input.json"), &rig()).expect("pipeline");
    serde_json::from_str(&got.to_string()).unwrap()
}

fn row(doc: &Value, n: i64) -> &Value {
    doc["prs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["number"] == n)
        .unwrap_or_else(|| panic!("no PR #{n}"))
}

/// Why: the stretch cases' parity bar: the whole document, byte for byte.
/// What: the port's `pipeline_json` on `waits.input.json` equals the golden.
/// Test: this test.
#[test]
fn waits_cases_match_python_goldens() {
    let got = pipeline_json(&read("waits.input.json"), &rig()).expect("pipeline");
    assert_eq!(format!("{got}\n"), read("waits.expected.json"));
}

/// Why: `level(wait_s, amber, red)` turns at exactly AMBER_S (3600) and
/// RED_S (21600).
/// What: owner items aged one second short of and exactly at each bound.
/// Test: this test.
#[test]
fn wait_levels_turn_at_amber_and_red() {
    let doc = port();
    for (n, wait_s, level) in [
        (11, 3599, "ok"),
        (12, 3600, "amber"),
        (13, 21599, "amber"),
        (14, 21600, "red"),
    ] {
        let w = &row(&doc, n)["wait"];
        assert_eq!(
            (w["wait_s"].as_i64(), w["level"].as_str()),
            (Some(wait_s), Some(level)),
            "#{n}"
        );
        assert_eq!(w["kind"], "owner", "#{n}");
    }
}

/// Why: `failing_checks` names each failing conclusion and status state,
/// falls back name, context, `check`, caps at three; a failed CI whose
/// checks it does not name reads `a check`.
/// What: the `on` text of each failing-CI PR's Fix wait.
/// Test: this test.
#[test]
fn failing_checks_name_each_failure_and_fall_back() {
    let doc = port();
    for (n, names) in [
        (21, "chk-failure"),
        (22, "chk-timed_out"),
        (23, "chk-cancelled"),
        (24, "chk-action_required"),
        (25, "chk-startup_failure"),
        (26, "ctx-failure"),
        (27, "ctx-error"),
        (28, "a, ctx-b, check"),
        (29, "a check"),
        (30, "f1, f2, f3"),
    ] {
        let w = &row(&doc, n)["wait"];
        assert_eq!(w["kind"], "fix", "#{n}");
        assert_eq!(w["on"], format!("author fix: CI failed ({names})"), "#{n}");
    }
}

/// Why: `unfinished_checks` lists a pending status context (or `status`),
/// every check not COMPLETED (or `check`), three names and `+N`.
/// What: the `on` text of each running-CI PR's wait.
/// Test: this test.
#[test]
fn unfinished_checks_list_three_and_count_the_rest() {
    let doc = port();
    let at = " (runner unknown (jobs not fetched))";
    for (n, names) in [
        (31, "ctx-p, status, check"),
        (32, "q1, q2, q3 +2"),
        (33, "u1, u2, u3 +1"),
    ] {
        let w = &row(&doc, n)["wait"];
        assert_eq!(w["kind"], "ci", "#{n}");
        assert_eq!(w["on"], format!("CI run: {names}{at}"), "#{n}");
    }
}

/// Why: the review chip reads Review for a GitHub review and Critic for a
/// critic line or no record.
/// What: the review chip's label of each review case.
/// Test: this test.
#[test]
fn review_chip_is_critic_unless_github_reviewed() {
    let doc = port();
    for (n, label) in [
        (41, "Review"),
        (42, "Review"),
        (43, "Critic"),
        (44, "Critic"),
        (45, "Critic"),
    ] {
        let chain = row(&doc, n)["chain"].as_array().unwrap();
        let chip = chain.iter().find(|c| c["key"] == "review").unwrap();
        assert_eq!(chip["label"], label, "#{n}");
    }
}
