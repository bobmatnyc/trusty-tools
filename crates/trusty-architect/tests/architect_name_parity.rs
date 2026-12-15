//! #12294 C4b: `run_rc_restore`, `rc_step`, `architect_rc_step` and
//! `architect_name_step` against goldens recorded from the freeze by
//! `tests/fixtures/architect_name/gen.py`, with a scripted runner and a
//! scripted tmux for the owner read and the re-check capture.
//!
//! One departure is normalised here: a tmux error reads as the crate's
//! `TmuxError` text (`tmux <verb>: exit Some(1): <stderr>`) where the
//! prototype's `tmux()` writes `<verb>: <stderr>`.

use std::path::Path;

use serde_json::{Map, Value, json};
use trusty_architect::ScriptedTmux;
use trusty_architect::classify::{BoxReading, PaneInfo, parse_pane};
use trusty_architect::poller::architect_rc::{
    ArchitectIo, PM_IDLE_BOXES, RC_SCRIPT, RC_TIMEOUT, RcExit, RcRun, RcStatus,
    architect_name_step, architect_rc_step, rc_restore_argv, rc_restore_result, rc_step,
};
use trusty_architect::{InputState, PaneId};

mod golden_source;

/// The pane id every golden step names.
const PANE: &str = "%5";

fn golden() -> Value {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/architect_name/golden.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[test]
fn architect_name_golden_records_its_source() {
    assert_eq!(
        golden_source::source_problems(&golden()),
        Vec::<String>::new()
    );
}

fn status_of(s: &str) -> RcStatus {
    match s {
        "restored" => RcStatus::Restored,
        "skipped" => RcStatus::Skipped,
        "failed" => RcStatus::Failed,
        other => panic!("unknown status {other}"),
    }
}

fn run_of(v: &Value) -> RcRun {
    RcRun::new(status_of(v[0].as_str().unwrap()), v[1].as_str().unwrap())
}

/// `dict(parse_pane(capture), **set)` for the keys the steps read.
fn info_of(step: &Value) -> PaneInfo {
    let mut info = parse_pane(step["capture"].as_str().unwrap());
    for (k, v) in step["set"].as_object().into_iter().flatten() {
        match k.as_str() {
            "busy" => info.busy = v.as_bool().unwrap(),
            "has_box" => info.has_box = v.as_bool().unwrap(),
            "rc_failed" => info.rc_failed = v.as_bool().unwrap(),
            "rc_active" => info.rc_active = v.as_bool().unwrap(),
            "session_name" => info.session_name = v.as_str().unwrap().to_owned(),
            "account" => info.account = v.as_str().map(str::to_owned),
            "box" => {
                let s = v.as_str().unwrap();
                info.box_reading = match s {
                    "dialog" => BoxReading::Dialog,
                    _ => BoxReading::Input(s.parse::<InputState>().unwrap()),
                };
            }
            other => panic!("unscripted info key {other}"),
        }
    }
    info
}

/// A tmux that answers the step's owner reads (as `display-message` prints
/// them, newline-terminated) and re-check captures (verbatim) in order.
fn tmux_of(step: &Value) -> ScriptedTmux {
    let mut tmux = ScriptedTmux::new();
    for (key, verb, end) in [
        ("owners", "display-message", "\n"),
        ("fresh", "capture-pane", ""),
    ] {
        for a in step[key].as_array().into_iter().flatten() {
            tmux = match a.get("raise") {
                Some(msg) => tmux.fail(verb, msg.as_str().unwrap()),
                None => tmux.script(verb, &format!("{}{end}", a.as_str().unwrap())),
            };
        }
    }
    tmux
}

/// `["owner"|"capture", pane]` per tmux call, in order.
fn reads_of(tmux: &ScriptedTmux) -> Vec<Value> {
    tmux.calls()
        .iter()
        .map(|argv| {
            let kind = match argv[0].as_str() {
                "display-message" => "owner",
                "capture-pane" => "capture",
                other => panic!("unexpected tmux verb {other}"),
            };
            let t = argv.iter().position(|a| a == "-t").unwrap();
            json!([kind, argv[t + 1]])
        })
        .collect()
}

/// The prototype's wording of a tmux error (see the module doc).
fn normalise(v: Value) -> Value {
    let mut s = v.to_string();
    for verb in ["display-message", "capture-pane"] {
        s = s.replace(
            &format!("tmux {verb}: exit Some(1): "),
            &format!("{verb}: "),
        );
    }
    serde_json::from_str(&s).unwrap()
}

fn run_restore(case: &Value) -> Value {
    let session = case["session"].as_str().unwrap();
    let rename_only = case["rename_only"] == json!(true);
    let proc_ = &case["proc"];
    let exit = match proc_["raise"].as_str() {
        Some("timeout") => RcExit::TimedOut,
        Some(_) => RcExit::NotRun(proc_["msg"].as_str().unwrap()),
        None => RcExit::Exited {
            code: i32::try_from(proc_["code"].as_i64().unwrap()).unwrap(),
            stdout: proc_["stdout"].as_str().unwrap(),
        },
    };
    let r = rc_restore_result(session, exit);
    json!({
        "argv": rc_restore_argv(RC_SCRIPT, session, rename_only),
        "timeout": RC_TIMEOUT,
        "result": [r.status.as_str(), r.detail],
    })
}

fn run_steps(case: &Value) -> Vec<Value> {
    let fun = case["fn"].as_str().unwrap();
    let mut state: Map<String, Value> = serde_json::from_value(case["state"].clone()).unwrap();
    let pane = PaneId::parse(PANE).unwrap();
    let mut out = Vec::new();
    for step in case["steps"].as_array().unwrap() {
        let now = step["now"].as_f64().unwrap();
        let info = info_of(step);
        let tmux = tmux_of(step);
        let mut runs: Vec<Value> = step["runs"].as_array().cloned().unwrap_or_default();
        runs.reverse();
        let mut calls: Vec<Value> = Vec::new();
        let mut rec = Map::new();
        if fun == "rc_step" {
            let boxes: Vec<&str> = match step["idle_boxes"].as_array() {
                Some(b) => b.iter().map(|x| x.as_str().unwrap()).collect(),
                None => PM_IDLE_BOXES.to_vec(),
            };
            let mut runner = |s: &str| -> RcRun {
                calls.push(json!([s, false]));
                run_of(&runs.pop().expect("a scripted run"))
            };
            let session = step["session"].as_str().unwrap();
            let alerts = rc_step(
                &mut state,
                session,
                pane.as_target(),
                &info,
                now,
                &mut runner,
                &boxes,
            );
            rec.insert("alerts".into(), serde_json::to_value(alerts).unwrap());
        } else {
            let mut runner = |s: &str, rename_only: bool| -> RcRun {
                calls.push(json!([s, rename_only]));
                run_of(&runs.pop().expect("a scripted run"))
            };
            let mut io = ArchitectIo {
                tmux: &tmux,
                check_owner: !step["owners"].is_null(),
                runner: &mut runner,
            };
            if fun == "architect_rc" {
                let r = architect_rc_step(&mut state, &pane, &info, now, &mut io);
                rec.insert("alerts".into(), serde_json::to_value(r.alerts).unwrap());
                rec.insert("ran".into(), json!(r.ran));
                rec.insert("fanout".into(), json!(r.fanout));
            } else {
                let reconnect = case["reconnect"] == json!(true);
                let r = architect_name_step(&mut state, &pane, &info, now, &mut io, reconnect);
                rec.insert("alerts".into(), serde_json::to_value(r.alerts).unwrap());
                rec.insert("ran".into(), json!(r.ran));
                rec.insert("log".into(), json!(r.log));
            }
        }
        assert!(runs.is_empty(), "{}: unused runs", case["name"]);
        rec.insert("calls".into(), json!(calls));
        rec.insert("reads".into(), json!(reads_of(&tmux)));
        rec.entry("log").or_insert_with(|| json!([]));
        rec.insert("state".into(), Value::Object(state.clone()));
        out.push(normalise(Value::Object(rec)));
    }
    out
}

/// Every case's results, runner calls, tmux reads, log and state must equal the freeze's.
#[test]
fn architect_rc_matches_the_freeze_goldens() {
    let g = golden();
    assert_eq!(g["pane"], json!(PANE));
    let cases = g["cases"].as_array().unwrap();
    assert!(cases.len() >= 48, "every recorded case");
    let mut failed = Vec::new();
    for case in cases {
        if case["fn"] == "rc_restore" {
            let got = run_restore(case);
            if got != case["expect"] {
                failed.push(format!(
                    "{}:\n got  {got}\n want {}",
                    case["name"], case["expect"]
                ));
            }
            continue;
        }
        let got = run_steps(case);
        let want = case["expect"].as_array().unwrap();
        assert_eq!(got.len(), want.len(), "{}", case["name"]);
        for (i, (got, want)) in got.iter().zip(want).enumerate() {
            if got != want {
                failed.push(format!(
                    "{} step {i}:\n got  {got}\n want {want}",
                    case["name"]
                ));
            }
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

const NOW: f64 = 1_797_325_200.0;

/// An idle Architect screen whose box top rule carries `label`.
fn screen(label: &str, status_tail: &str) -> String {
    let top = if label.is_empty() {
        "─".repeat(40)
    } else {
        format!("{} {label} {}", "─".repeat(40), "─".repeat(4))
    };
    format!(
        "⏺ Done.\n\n✻ Worked for 3m 2s\n\n{top}\n❯ \n{}\n  Opus 4.6 | ✻work | ctx 20% |{status_tail}\n",
        "─".repeat(44)
    )
}

fn never_run(_: &str, _: bool) -> RcRun {
    panic!("the runner must not be called")
}

/// Why: `run_rc_restore` fails a run it could not finish, never raises.
/// What: a timeout, a spawn error and a non-zero exit with no session line
/// are each `failed` with the prototype's detail.
/// Test: `rc_restore_result_reports_timeout_and_spawn_failure`.
#[test]
fn rc_restore_result_reports_timeout_and_spawn_failure() {
    let r = rc_restore_result("tm-a", RcExit::TimedOut);
    assert_eq!(r, RcRun::new(RcStatus::Failed, "timeout after 120s"));
    let r = rc_restore_result("tm-a", RcExit::NotRun("No such file or directory"));
    assert_eq!(
        r,
        RcRun::new(
            RcStatus::Failed,
            "cannot run rc-restore.sh: No such file or directory"
        )
    );
    let exit = RcExit::Exited {
        code: 1,
        stdout: "garbage\n",
    };
    assert_eq!(
        rc_restore_result("tm-a", exit),
        RcRun::new(RcStatus::Failed, "exit 1")
    );
}

/// Why: a failed restore must reach the Architect and must not rerun at once.
/// What: a runner failure with no detail alerts `rc_failed: failed`, stamps
/// `last` and resets the skip count; the next poll inside the debounce is quiet.
/// Test: `rc_step_runner_failure_alerts_rc_failed`.
#[test]
fn rc_step_runner_failure_alerts_rc_failed() {
    let info = parse_pane(&screen("tm-a", " /rc failed"));
    assert!(info.rc_failed);
    let mut state = Map::new();
    let mut runner = |_: &str| RcRun::new(RcStatus::Failed, "");
    let a = rc_step(
        &mut state,
        "tm-a",
        "%1",
        &info,
        NOW,
        &mut runner,
        &PM_IDLE_BOXES,
    );
    assert_eq!(a.len(), 1);
    assert_eq!(
        (a[0].kind.as_str(), a[0].detail.as_str()),
        ("rc_failed", "failed")
    );
    assert_eq!(state["rc"]["tm-a"], json!({"last": NOW, "skips": 0}));
    let mut panics = |_: &str| -> RcRun { panic!("debounced") };
    let a = rc_step(
        &mut state,
        "tm-a",
        "%1",
        &info,
        NOW + 1.0,
        &mut panics,
        &PM_IDLE_BOXES,
    );
    assert!(a.is_empty());
}

/// Why: a re-check that cannot read the pane must never type into it.
/// What: a failed capture and an unparseable capture are skips: the runner is
/// not called, `ran` is false and the skip count rises.
/// Test: `architect_rc_capture_error_is_a_skip_and_types_nothing`.
#[test]
fn architect_rc_capture_error_is_a_skip_and_types_nothing() {
    let pane = PaneId::parse("%5").unwrap();
    let info = parse_pane(&screen("tm-architect", " /rc failed"));
    let tmux = ScriptedTmux::new()
        .fail("capture-pane", "can't find pane: %5")
        .script("capture-pane", "\u{1b}[\u{1b}]garbage with no box\n");
    let mut runner = never_run;
    let mut io = ArchitectIo {
        tmux: &tmux,
        check_owner: false,
        runner: &mut runner,
    };
    let mut state = Map::new();
    let r = architect_rc_step(&mut state, &pane, &info, NOW, &mut io);
    assert!(!r.ran && !r.fanout && r.alerts.is_empty(), "{r:?}");
    let r = architect_rc_step(&mut state, &pane, &info, NOW + 30.0, &mut io);
    assert!(!r.ran && r.alerts.is_empty(), "{r:?}");
    assert_eq!(state["rc"]["tm-architect"]["skips"], json!(2));
    assert!(tmux.sends().is_empty());
}

/// Why: the name step must log a failed re-check and type nothing.
/// What: a failed capture is one `poll.log` line naming the error; no alert,
/// no run, `last` unchanged.
/// Test: `architect_name_capture_error_logs_and_types_nothing`.
#[test]
fn architect_name_capture_error_logs_and_types_nothing() {
    let pane = PaneId::parse("%5").unwrap();
    let info = parse_pane(&screen("", ""));
    assert!(info.has_box && info.session_name.is_empty());
    let tmux = ScriptedTmux::new().fail("capture-pane", "boom");
    let mut runner = never_run;
    let mut io = ArchitectIo {
        tmux: &tmux,
        check_owner: false,
        runner: &mut runner,
    };
    let mut state = Map::new();
    let r = architect_name_step(&mut state, &pane, &info, NOW, &mut io, false);
    assert!(!r.ran && r.alerts.is_empty());
    assert_eq!(
        r.log,
        ["architect name re-check capture ERROR tmux capture-pane: exit Some(1): boom"]
    );
    assert_eq!(state["architect_name"], json!({"last": 0}));
}

/// Why: the prototype raises on a stored book of the wrong type; the port
/// reads it as the seed instead (#12294), so one bad key never stops a cycle.
/// What: a non-numeric `last` and an `architect_name` stored as a string read
/// as fresh books and are rewritten by the next run.
/// Test: `state_of_the_wrong_type_reads_as_the_seed`.
#[test]
fn state_of_the_wrong_type_reads_as_the_seed() {
    let pane = PaneId::parse("%5").unwrap();
    let mut state: Map<String, Value> =
        serde_json::from_value(json!({"rc": {"tm-a": {"last": "soon"}}, "architect_name": "x"}))
            .unwrap();
    let info = parse_pane(&screen("tm-a", " /rc failed"));
    let mut ok = |_: &str| RcRun::new(RcStatus::Restored, "u");
    let a = rc_step(
        &mut state,
        "tm-a",
        "%1",
        &info,
        NOW,
        &mut ok,
        &PM_IDLE_BOXES,
    );
    assert_eq!(a.len(), 1);
    assert_eq!(state["rc"], json!({"tm-a": {"last": NOW, "skips": 0}}));
    let tmux = ScriptedTmux::new().script("capture-pane", &screen("", ""));
    let mut named = |_: &str, rename_only: bool| {
        assert!(rename_only);
        RcRun::new(RcStatus::Restored, "tm-architect")
    };
    let mut io = ArchitectIo {
        tmux: &tmux,
        check_owner: false,
        runner: &mut named,
    };
    let unnamed = parse_pane(&screen("", ""));
    let r = architect_name_step(&mut state, &pane, &unnamed, NOW, &mut io, false);
    assert!(r.ran);
    assert_eq!(state["architect_name"], json!({"last": NOW}));
}
