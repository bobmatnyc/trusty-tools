//! #12294 W3e-1: the ctx-watch goldens replay against the port.
//!
//! `fixtures/ctxwatch/gen.py` ran the bundled `ctx-watch.py`
//! (`python/trusty-architect/scripts` at `6ef3c3d5ad`, #12433; recorded from the
//! P2 freeze `0fbbc81eed` before) on synthetic worlds: a session registry (pid 1 alive, pid
//! 99999999 dead; liveness is `kill(pid, 0)`, nothing is signalled),
//! transcripts, IL state, a schedule, `ctx-cycle.jsonl` and a debounce
//! state, all under one temp dir. Each run here rebuilds the world, runs
//! `ctxwatch::cli::run` with the same argv and environment, and must match
//! stdout, exit code, the debounce state bytes and the proxy log bytes. The
//! port's stderr is the script's plus its `ctx-watch: warning:` lines;
//! [`WARNINGS`] pins which case warns about what, and every other case must
//! not warn. [`DEPARTURES`] lists the case the port answers differently on
//! purpose (see the README), with the check that holds instead;
//! [`ARCHITECT_BAR`] is the kept Architect-only bar (#12433).

mod golden_source;

use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use golden_source::bundled_source_problems;
use serde_json::Value;
use trusty_architect::SystemClock;
use trusty_architect::ctxwatch::cli::{Deps, live_pid, run};

fn golden() -> Value {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ctxwatch/golden.json");
    serde_json::from_str(&std::fs::read_to_string(p).expect("golden")).expect("json")
}

/// The port's warning lines, by case: each listed text must appear.
const WARNINGS: [(&str, &[&str]); 5] = [
    (
        "registry-dead-pid-and-other-session",
        &["4.json skipped", "5.json skipped: no integer pid"],
    ),
    (
        "registry-missing",
        &["session registry <W>/no-such-dir is unreadable"],
    ),
    ("il-state-unreadable", &["datg/state.json does not load"]),
    ("schedule-missing", &["il-schedule.json is missing"]),
    (
        "s1-consumed-by-a-live-clear",
        &["ctx-cycle.jsonl has 1 line(s)"],
    ),
];

/// Cases where the script crashes with a traceback; the port prints one
/// `ctx-watch: <Class>: ...` line instead. Stdout, code and files still match.
const DEPARTURES: [&str; 1] = ["schedule-bad-threshold-stops"];

/// #12294 ruling (Architect 12:14Z): cases whose debounce state exists but
/// does not load. The script reads it as `{}`, re-fires S2/S4 and
/// overwrites it; the port leaves the file as it was, withholds S2/S4,
/// prints one `ctx-watch: error: ` line and exits 1.
const FAIL_CLOSED: [&str; 1] = ["state-malformed-reads-empty"];

/// #12433: the port keeps the Architect-only bar (`thresholds.architect_bar_ctx`,
/// D8f) that the bundled copy dropped. In this case the Architect's guard
/// moves to 110% of 450k, so the bundled copy's `tm-architect` S5 line is not
/// printed and its proxy row fires S2 only.
const ARCHITECT_BAR: &str = "architect-bar";

/// The bundled answer with the Architect's S5 withheld, for [`ARCHITECT_BAR`].
fn without_architect_s5(text: &str) -> String {
    let arch = r#""session": "tm-architect""#;
    text.split_inclusive('\n')
        .filter(|l| !(l.contains(arch) && l.contains(r#""signal": "S5""#)))
        .map(|l| {
            if l.contains(arch) {
                l.replace(r#""fired": ["S2", "S5"]"#, r#""fired": ["S2"]"#)
            } else {
                l.to_owned()
            }
        })
        .collect()
}

const WARN: &str = "ctx-watch: warning: ";

/// Why: a golden is parity evidence only against the scripts it came from.
/// What: #12433: `bundled_source` names the bundled commit and the two scripts the run loaded.
/// Test: this test.
#[test]
fn ctxwatch_golden_records_its_source() {
    let g = golden();
    assert_eq!(bundled_source_problems(&g), Vec::<String>::new());
    for s in ["ctx-watch.py", "self-ctx.py"] {
        assert!(
            g["bundled_source"]["scripts"].get(s).is_some(),
            "{s} has no source"
        );
    }
}

struct World {
    _dir: tempfile::TempDir,
    w: String,
}

fn build(case: &Value) -> World {
    let dir = tempfile::tempdir().expect("tempdir");
    let w = dir
        .path()
        .canonicalize()
        .expect("canonical")
        .to_string_lossy()
        .into_owned();
    let at = |rel: &str| PathBuf::from(format!("{w}/{rel}"));
    for d in case["dirs"].as_array().expect("dirs") {
        std::fs::create_dir_all(at(d.as_str().expect("dir"))).expect("mkdir");
    }
    for (rel, text) in case["files"].as_object().expect("files") {
        let p = at(rel);
        std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        std::fs::write(&p, text.as_str().expect("text").replace("<W>", &w)).expect("write");
    }
    for (rel, t) in case["mtimes"].as_object().expect("mtimes") {
        let when = UNIX_EPOCH + Duration::from_secs(t.as_u64().expect("mtime"));
        File::options()
            .write(true)
            .open(at(rel))
            .and_then(|f| f.set_modified(when))
            .expect("mtime");
    }
    World { _dir: dir, w }
}

fn read(p: &str) -> Value {
    std::fs::read_to_string(p).map_or(Value::Null, Value::String)
}

/// Splits the port's stderr into the script's lines and its warnings.
fn split(stderr: &str) -> (String, Vec<String>) {
    let mut script = String::new();
    let mut warns = Vec::new();
    for line in stderr.split_inclusive('\n') {
        if line.starts_with(WARN) {
            warns.push(line.trim_end().to_owned());
        } else {
            script.push_str(line);
        }
    }
    (script, warns)
}

/// Why: the port is a drop-in only if every recorded run answers as the script did.
/// What: replays each case's runs on a rebuilt world; see the module doc.
/// Test: this test.
#[test]
fn ctxwatch_goldens_replay_against_the_port() {
    let g = golden();
    let base_env = g["env"].as_object().expect("env").clone();
    let mut problems = Vec::new();
    let mut seen_warned = Vec::new();
    for case in g["cases"].as_array().expect("cases") {
        let name = case["name"].as_str().expect("name");
        let world = build(case);
        let w = &world.w;
        let mut env: Vec<(String, String)> = base_env
            .iter()
            .chain(case["env"].as_object().expect("env"))
            .map(|(k, v)| (k.clone(), v.as_str().expect("v").replace("<W>", w)))
            .collect();
        env.reverse(); // a case's own value wins: the lookup takes the first match
        let lookup = |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        let home = PathBuf::from(w);
        let deps = Deps {
            clock: &SystemClock,
            env: &lookup,
            checkout: None,
            home: &home,
            alive: &live_pid,
        };
        let mut warned = Vec::new();
        for (i, want) in case["runs"].as_array().expect("runs").iter().enumerate() {
            let args: Vec<String> = want["args"]
                .as_array()
                .expect("args")
                .iter()
                .map(|a| a.as_str().expect("arg").to_owned())
                .collect();
            let out = run(&args, &deps);
            let scrub = |s: &str| s.replace(w.as_str(), "<W>");
            let (script_err, warns) = split(&scrub(&out.stderr));
            warned.extend(warns);
            let tag = format!("{name} run {i}");
            let mut check = |what: &str, got: Value, exp: &Value| {
                if &got != exp {
                    problems.push(format!("{tag}: {what}: got {got} want {exp}"));
                }
            };
            if FAIL_CLOSED.contains(&name) {
                fail_closed(case, want, &scrub(&out.stdout), &script_err, out.code, w)
                    .into_iter()
                    .for_each(|p| problems.push(format!("{tag}: {p}")));
                continue;
            }
            check("code", Value::from(out.code), &want["code"]);
            let mut want = want.clone();
            if name == ARCHITECT_BAR {
                for k in ["stdout", "proxy"] {
                    let text = want[k].as_str().map(without_architect_s5);
                    want[k] = text.map_or(Value::Null, Value::String);
                }
            }
            let want = &want;
            check("stdout", Value::String(scrub(&out.stdout)), &want["stdout"]);
            if DEPARTURES.contains(&name) {
                let last = want["stderr"]
                    .as_str()
                    .expect("stderr")
                    .lines()
                    .last()
                    .unwrap_or_default();
                let class = last.split(':').next().unwrap_or_default();
                let ok = script_err.starts_with(&format!("ctx-watch: {class}: "));
                check("stderr class", Value::Bool(ok), &Value::Bool(true));
            } else {
                check("stderr", Value::String(script_err), &want["stderr"]);
            }
            check(
                "state",
                read(&format!("{w}/inbox/ctx-watch-state.json")),
                &want["state"],
            );
            check(
                "state_tmp",
                Value::Bool(Path::new(&format!("{w}/inbox/ctx-watch-state.json.tmp")).exists()),
                &want["state_tmp"],
            );
            check(
                "proxy",
                read(&format!("{w}/usage/ctx-proxy.jsonl")),
                &want["proxy"],
            );
        }
        match WARNINGS.iter().find(|(c, _)| *c == name) {
            Some((_, texts)) => {
                seen_warned.push(name);
                for t in *texts {
                    if !warned.iter().any(|l| l.contains(t)) {
                        problems.push(format!("{name}: no warning containing {t:?}: {warned:?}"));
                    }
                }
            }
            None if !warned.is_empty() => {
                problems.push(format!("{name}: unexpected warnings {warned:?}"))
            }
            None => {}
        }
    }
    assert_eq!(
        seen_warned.len(),
        WARNINGS.len(),
        "a WARNINGS case is missing from the golden"
    );
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// What a [`FAIL_CLOSED`] run must show instead of the script's answer:
/// stdout without the S2/S4 lines, the state file's bytes unchanged, the
/// proxy log as recorded but with S2 out of `fired`, one error line, exit 1.
fn fail_closed(
    case: &Value,
    want: &Value,
    stdout: &str,
    err: &str,
    code: i32,
    w: &str,
) -> Vec<String> {
    let mut problems = Vec::new();
    let kept: String = want["stdout"]
        .as_str()
        .expect("stdout")
        .split_inclusive('\n')
        .filter(|l| !l.contains(r#""signal": "S2""#) && !l.contains(r#""signal": "S4""#))
        .collect();
    if stdout != kept {
        problems.push(format!("stdout: got {stdout:?} want {kept:?}"));
    }
    let before = &case["files"]["inbox/ctx-watch-state.json"];
    let after = read(&format!("{w}/inbox/ctx-watch-state.json"));
    if &after != before {
        problems.push(format!("state: got {after} want unchanged {before}"));
    }
    let proxy = want["proxy"]
        .as_str()
        .map(|t| t.replace(r#""fired": ["S2"]"#, r#""fired": []"#));
    if read(&format!("{w}/usage/ctx-proxy.jsonl")) != proxy.map_or(Value::Null, Value::String) {
        problems.push("proxy differs from the golden with S2 withheld".to_owned());
    }
    if code != 1 || !err.starts_with("ctx-watch: error: debounce state ") {
        problems.push(format!("code {code}, stderr {err:?}"));
    }
    problems
}

/// Why: a bad command line must read as the script's.
/// What: `-h`, an unknown option, a missing value and an extra argument.
/// Test: this test.
#[test]
fn ctxwatch_cli_goldens_replay_against_the_port() {
    let home = PathBuf::from("/nonexistent-ctxwatch-home");
    let deps = Deps {
        clock: &SystemClock,
        env: &|_| None,
        checkout: None,
        home: &home,
        alive: &|_| false,
    };
    for want in golden()["cli"].as_array().expect("cli") {
        let args: Vec<String> = want["args"]
            .as_array()
            .expect("args")
            .iter()
            .map(|a| a.as_str().expect("arg").to_owned())
            .collect();
        let out = run(&args, &deps);
        assert_eq!(
            out.stdout,
            want["stdout"].as_str().expect("out"),
            "{args:?}"
        );
        assert_eq!(
            out.stderr,
            want["stderr"].as_str().expect("err"),
            "{args:?}"
        );
        assert_eq!(
            i64::from(out.code),
            want["code"].as_i64().expect("code"),
            "{args:?}"
        );
    }
}

/// Why: #12294 departure: a default path with no checkout refuses instead of reading a cwd-relative tree.
/// What: no `IL_SCHEDULE` and no checkout exits 1 naming the variable, and writes nothing.
/// Test: this test.
#[test]
fn ctxwatch_without_a_checkout_or_variables_refuses() {
    let home = PathBuf::from("/nonexistent-ctxwatch-home");
    let deps = Deps {
        clock: &SystemClock,
        env: &|_| None,
        checkout: None,
        home: &home,
        alive: &|_| false,
    };
    let out = run(&["--now".into(), "2026-10-17T06:00:00Z".into()], &deps);
    assert_eq!(out.code, 1);
    assert!(out.stdout.is_empty());
    assert!(
        out.stderr.contains("(or set SUPERVISOR_INBOX_DIR)"),
        "{}",
        out.stderr
    );
}

/// Why: the shipped binary must route the verb to the port with the real clock and liveness.
/// What: runs `trusty-architect-il-jobs ctx-watch` on the `s5-guard` world and
/// compares its stdout and state with the golden; a missing verb exits 2.
/// Test: this test.
#[test]
fn the_binary_runs_ctx_watch() {
    let g = golden();
    let case = g["cases"]
        .as_array()
        .expect("cases")
        .iter()
        .find(|c| c["name"] == "s5-guard")
        .expect("s5-guard");
    let world = build(case);
    let w = &world.w;
    let bin = env!("CARGO_BIN_EXE_trusty-architect-il-jobs");
    let mut cmd = std::process::Command::new(bin);
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", w)
        .current_dir(w)
        .args(["ctx-watch", "--now", "2026-10-17T06:00:00Z"]);
    for (k, v) in g["env"].as_object().expect("env") {
        cmd.env(k, v.as_str().expect("v").replace("<W>", w));
    }
    let out = cmd.output().expect("run");
    let want = &case["runs"][0];
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        want["stdout"].as_str().expect("out")
    );
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        read(&format!("{w}/inbox/ctx-watch-state.json")),
        want["state"]
    );
    let none = std::process::Command::new(bin)
        .env_clear()
        .output()
        .expect("run");
    assert_eq!(none.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&none.stderr)
            .starts_with("usage: trusty-architect-il-jobs ctx-watch")
    );
}

/// Why: the golden's alive and dead pids must read so here too, or every registry case is moot.
/// What: pid 1 is alive (EPERM counts), the recorded dead pid is not.
/// Test: this test.
#[test]
fn the_golden_pids_read_alive_and_dead() {
    let g = golden();
    assert!(live_pid(g["live_pid"].as_i64().expect("live")));
    assert!(!live_pid(g["dead_pid"].as_i64().expect("dead")));
}

/// Why: #12433 ruling: the built-in bar is the bundled copy's, 250k with
/// "approaching" at 220k; the poller's PM bar (bundled `ctx_bar.py`) stays 350k.
/// What: `DEFAULT_THRESHOLDS` and `thresholds_for` with no schedule thresholds.
/// Test: this test.
#[test]
fn ctx_watch_defaults_are_the_bundled_250k_bar() {
    use trusty_architect::ctxwatch::{DEFAULT_THRESHOLDS, thresholds_for};
    use trusty_architect::il::json::Json;
    use trusty_architect::poller::ctx_bar::{PM_APPROACH, PM_BAR};
    let get = |k: &str| {
        DEFAULT_THRESHOLDS
            .iter()
            .find(|(n, _)| *n == k)
            .map(|(_, v)| *v)
    };
    assert_eq!(get("bar_ctx"), Some(250_000));
    assert_eq!(get("approach_ctx"), Some(220_000));
    let sched = Json::parse(r#"{"sessions": []}"#).expect("sched");
    let entry = Json::parse(r#"{"name": "tm-x", "project": "/p"}"#).expect("entry");
    let th = thresholds_for(&sched, &entry).expect("thresholds");
    assert_eq!(th.num("bar_ctx").expect("bar"), 250_000.0);
    assert_eq!(th.num("approach_ctx").expect("approach"), 220_000.0);
    assert_eq!((PM_BAR, PM_APPROACH), (350_000, 315_000));
}

/// Why: #12433 ruling: an installation's own bar lives in its schedule and wins.
/// What: `thresholds.bar_ctx` / `approach_ctx` in the schedule override the
/// defaults, and an entry's own `thresholds` override the schedule's.
/// Test: this test.
#[test]
fn ctx_watch_schedule_thresholds_win_over_the_defaults() {
    use trusty_architect::ctxwatch::thresholds_for;
    use trusty_architect::il::json::Json;
    let sched = Json::parse(r#"{"thresholds": {"bar_ctx": 350000, "approach_ctx": 315000}}"#)
        .expect("sched");
    let entry = Json::parse(r#"{"name": "tm-x", "project": "/p"}"#).expect("entry");
    let th = thresholds_for(&sched, &entry).expect("thresholds");
    assert_eq!(th.num("bar_ctx").expect("bar"), 350_000.0);
    assert_eq!(th.num("approach_ctx").expect("approach"), 315_000.0);
    let own = Json::parse(r#"{"name": "tm-x", "thresholds": {"bar_ctx": 300000}}"#)
        .expect("own");
    let th = thresholds_for(&sched, &own).expect("thresholds");
    assert_eq!(th.num("bar_ctx").expect("bar"), 300_000.0);
    assert_eq!(th.num("approach_ctx").expect("approach"), 315_000.0);
}
