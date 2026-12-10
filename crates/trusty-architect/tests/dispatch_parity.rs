//! #12298: `il::dispatch` replays the golden recorded from the frozen Architect `datg.py` check-dispatch.
//!
//! Why: AC1 has `check-dispatch` replay byte for byte before the hooks switch:
//! the decision, the `DATG:` message, the verb's line and exit code, and the
//! exception a malformed state entry raises (the hook fails open on it).
//! What: `tests/fixtures/dispatch/gen.py` ran `dispatch_mode`, `task_mode`,
//! `task_problem` and `check_dispatch` from the Architect scripts at freeze
//! `78fc1e288861491591234216a2dc5647ba689f47` on SYNTHETIC states and prompts
//! at a fixed clock; each case is replayed against the port and compared. The
//! verbs stay refused from the CLI (Architect ruling (c)). No `python3` is needed.
//! Test: `dispatch_golden_replays_against_the_port`, `dispatch_golden_records_its_source`,
//! `check_dispatch_fails_open_on_a_malformed_goal`, `a_missing_or_malformed_state_does_not_load`,
//! `an_empty_ledger_allows_every_prompt`, `check_dispatch_is_still_refused_from_the_cli`.

mod golden_source;
mod il_support;

use std::path::Path;

use golden_source::source_problems;
use il_support::{fixture, project_with, run_at};
use serde_json::{Value, json};
use trusty_architect::il::Env;
use trusty_architect::il::Json;
use trusty_architect::il::dispatch::{
    check_dispatch, dispatch_mode, task_mode, task_problem, verb_line,
};
use trusty_architect::il::guards::PyErr;
use trusty_architect::il::store::{Paths, load_state};

type R = Result<(), Box<dyn std::error::Error>>;

/// Every golden case, in `gen.py` order (#12298).
const CASES: [&str; 78] = [
    "mode-default-after-block-date",
    "mode-default-before-block-date",
    "mode-default-at-block-date",
    "mode-config-warn",
    "mode-config-block",
    "mode-config-unknown",
    "mode-config-mode-list",
    "mode-block-after-future",
    "mode-block-after-past",
    "mode-block-after-lowercase",
    "mode-block-after-one-digit",
    "mode-block-after-seconds",
    "mode-block-after-bad",
    "mode-block-after-bad-day",
    "mode-block-after-empty",
    "mode-block-after-int",
    "mode-config-null",
    "mode-config-empty-list",
    "mode-config-list",
    "mode-config-string",
    "task-mode-config-refuse",
    "task-mode-config-refuse-before-block",
    "task-mode-env-refuse",
    "task-mode-env-bogus-file-refuse",
    "task-mode-config-warn-over-env",
    "task-mode-config-bogus",
    "allow-no-active-goal",
    "allow-no-goals",
    "allow-goal-and-task",
    "allow-task-only",
    "allow-task-unstamped",
    "allow-task-no-created",
    "allow-foreign-task",
    "allow-dashboard-task",
    "empty-prompt",
    "empty-prompt-warn-date",
    "goal-only",
    "goal-non-active",
    "goal-unknown",
    "goal-whitespace-run",
    "goal-no-space",
    "goal-run-on",
    "goal-letter-l",
    "goal-other-code",
    "goal-second-occurrence",
    "goal-unicode-space",
    "goal-followed-by-unicode-letter",
    "task-wrong-stamp",
    "task-unknown",
    "task-closed",
    "task-second-unknown",
    "task-foreign-then-unknown",
    "task-run-on-token",
    "task-unicode-stamp",
    "task-created-int",
    "task-created-short",
    "no-task-example-stamped",
    "no-task-example-unstamped",
    "no-task-no-open-task",
    "no-task-no-tasks",
    "top-goal-rank-tie",
    "top-goal-rank-float",
    "top-goal-rank-str",
    "top-goal-one-rank-null",
    "fault-goal-no-status",
    "fault-goal-no-id",
    "fault-goal-list-id",
    "fault-goal-not-object",
    "fault-goal-no-rank",
    "fault-goal-no-rank-unread",
    "fault-goal-ranks-mixed",
    "fault-goal-ranks-null",
    "fault-task-no-status",
    "fault-task-no-status-after-open",
    "fault-task-no-id",
    "fault-task-open-no-id",
    "fault-task-not-object",
    "fault-config-not-object-task-path",
];

fn golden() -> Result<Value, Box<dyn std::error::Error>> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/dispatch/golden.json");
    Ok(serde_json::from_str(&std::fs::read_to_string(path)?)?)
}

/// `{ok: value}` or `{error: "<Kind>: <msg>"}`, as `gen.py` records a call.
fn rec<T>(r: Result<T, PyErr>, ok: impl FnOnce(T) -> Value) -> Value {
    match r {
        Ok(v) => json!({ "ok": ok(v) }),
        Err(e) => json!({ "error": e.to_string() }),
    }
}

/// #12298: every recorded call on every case equals the port's answer.
#[test]
fn dispatch_golden_replays_against_the_port() -> R {
    let g = golden()?;
    let cases = g["cases"].as_array().ok_or("no cases")?;
    let names: Vec<&str> = cases.iter().filter_map(|c| c["name"].as_str()).collect();
    assert_eq!(names, CASES, "golden case order");
    let mut bad = Vec::new();
    for c in cases {
        let name = c["name"].as_str().ok_or("name")?;
        let st = Json::parse(c["state"].as_str().ok_or("state")?)?;
        let prompt = c["prompt"].as_str().ok_or("prompt")?;
        let now = c["now_us"].as_i64().ok_or("now_us")?;
        let ambient = c["ambient"].as_str().ok_or("ambient")?;
        let got = [
            ("dispatch_mode", rec(dispatch_mode(&st, now), |m| json!(m))),
            ("task_mode", rec(task_mode(&st, ambient), |m| json!(m))),
            ("task_problem", rec(task_problem(&st, prompt), |p| json!(p))),
            (
                "check_dispatch",
                rec(check_dispatch(&st, prompt, now, ambient), |(d, m)| {
                    json!([d, m])
                }),
            ),
            (
                "verb",
                rec(check_dispatch(&st, prompt, now, ambient), |(d, m)| {
                    let (line, code) = verb_line(d, &m);
                    json!([line, code])
                }),
            ),
        ];
        for (field, value) in got {
            if c[field] != value {
                bad.push(format!("{name}.{field}: want {} got {value}", c[field]));
            }
        }
    }
    assert!(
        bad.is_empty(),
        "{} mismatches:\n{}",
        bad.len(),
        bad.join("\n")
    );
    Ok(())
}

/// #12298: the golden names the freeze it was recorded from.
#[test]
fn dispatch_golden_records_its_source() -> R {
    let g = golden()?;
    assert_eq!(source_problems(&g), Vec::<String>::new());
    assert_eq!(
        g["source"]["commit"],
        "78fc1e288861491591234216a2dc5647ba689f47"
    );
    Ok(())
}

/// #12298: a goal without `status` raises `KeyError`, so the hook prints nothing.
#[test]
fn check_dispatch_fails_open_on_a_malformed_goal() -> R {
    let st = Json::parse(
        r#"{"code":"zq","v":1,"next":{},"goals":[{"id":"zq-G01","rank":1}],"items":[],"tasks":[]}"#,
    )?;
    let e = check_dispatch(&st, "Task: zq-T01", 0, "warn")
        .err()
        .ok_or("no error")?;
    assert_eq!(e.to_string(), "KeyError: 'status'");
    Ok(())
}

/// #12298: a missing, non-JSON or wrongly shaped `state.json` is refused before the check runs.
#[test]
fn a_missing_or_malformed_state_does_not_load() -> R {
    let tmp = tempfile::tempdir()?;
    let paths = Paths::at(tmp.path().to_path_buf());
    assert!(load_state(&paths).is_err(), "missing state loaded");
    for text in ["{oops", "[]", r#"{"code":"zq","v":1}"#] {
        std::fs::write(&paths.state, text)?;
        assert!(load_state(&paths).is_err(), "{text} loaded");
    }
    Ok(())
}

/// #12298: a ledger with no goals and no tasks allows any prompt, the empty one too.
#[test]
fn an_empty_ledger_allows_every_prompt() -> R {
    let st = Json::parse(r#"{"code":"zq","v":0,"next":{},"goals":[],"items":[],"tasks":[]}"#)?;
    for prompt in ["", "Goal: zq-G01", "Task: zq-T99@0101"] {
        assert_eq!(
            check_dispatch(&st, prompt, 0, "refuse")?,
            ("allow", String::new())
        );
    }
    assert_eq!(verb_line("allow", ""), ("allow".to_owned(), 0));
    Ok(())
}

/// #12298: ruling (c) keeps the verb unwired; the CLI still refuses it with exit 2 and no stdout.
#[test]
fn check_dispatch_is_still_refused_from_the_cli() -> R {
    let tmp = tempfile::tempdir()?;
    let project = project_with(tmp.path(), &fixture("base_datg"));
    let p = project.to_str().ok_or("path")?;
    let out = run_at(
        &[
            "datg",
            "--project",
            p,
            "check-dispatch",
            "--prompt",
            "Task: zz-T01",
        ],
        "",
        &Env::bare(tmp.path()),
        1_795_900_000,
    );
    assert_eq!((out.code, out.stdout.as_str()), (2, ""));
    assert!(
        out.stderr
            .contains("check-dispatch is not ported to trusty-architect-il"),
        "{}",
        out.stderr
    );
    Ok(())
}
