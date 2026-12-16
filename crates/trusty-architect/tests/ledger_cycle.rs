//! #12301 wire-3: the cycle's ledger step runs each step once, in Rust or in Python.
//!
//! A fake runner stands in for `fleet-poll-ledger.py`; every path is a
//! tempdir. The Rust steps run for real over the tempdir root.
//! `failed_rust_step_alerts_and_the_cycle_goes_on` lives in
//! `tests/ledger_step_fail_open.rs` (it builds against the base too).

mod cycle_support;

use std::cell::RefCell;
use std::fs;
use std::io;
use std::path::Path;
use std::process::{Command, Output};
use std::time::Duration;

use cycle_support::{Env, QuietHost, TestResult, fleet, screen};
use serde_json::Value;
use trusty_architect::FakeClock;
use trusty_architect::il::Json;
use trusty_architect::poller::steps::ledger_cycle::{
    PY_ONLY, RUST_STEPS, SHADOW_TAP, python_steps, run_rust_steps,
};
use trusty_architect::poller::steps::ledger_run::{Alerts, Factory, FleetPoll, Raised, STEPS};
use trusty_architect::poller::steps::ledger_shim::SHIM_ALERT;
use trusty_architect::poller::steps::scripts::{ChildOutput, ScriptSteps, Subprocess};
use trusty_architect::poller::{Config, PollSession, Runner};

/// Answers the ledger script with `{"alerts": [], "state": {}}`; records every argv.
#[derive(Default)]
struct FakeShim {
    calls: RefCell<Vec<Vec<String>>>,
}

impl FakeShim {
    fn shim_calls(&self) -> Vec<Vec<String>> {
        self.calls
            .borrow()
            .iter()
            .filter(|a| a.iter().any(|s| s.ends_with("fleet-poll-ledger.py")))
            .cloned()
            .collect()
    }
}

impl Subprocess for FakeShim {
    fn spawn_detached(&self, argv: &[String], _: Option<&Path>) -> io::Result<u32> {
        self.calls.borrow_mut().push(argv.to_vec());
        Ok(1)
    }
    fn output(&self, argv: &[String], _: Duration) -> io::Result<ChildOutput> {
        self.calls.borrow_mut().push(argv.to_vec());
        let shim = argv.iter().any(|a| a.ends_with("fleet-poll-ledger.py"));
        Ok(ChildOutput {
            code: Some(0),
            stdout: if shim {
                "{\"alerts\": [], \"state\": {}}\n".to_owned()
            } else {
                String::new()
            },
            stderr: String::new(),
        })
    }
}

fn with_script(env: &Env) -> io::Result<()> {
    fs::create_dir_all(env.root().join("scripts"))?;
    fs::write(env.root().join("scripts/fleet-poll-ledger.py"), "")
}

/// One cycle over `cfg`; returns the new alerts as `(kind, fingerprint, detail)`.
fn one_cycle(
    env: &Env,
    cfg: &Config,
    fake: &FakeShim,
    dry_run: bool,
) -> TestResult<Vec<(String, String, String)>> {
    let tmux = fleet(&[("tm-a", "%2", "claude")], &screen(10));
    let clock = FakeClock::new(1_796_126_400.0);
    let steps = ScriptSteps::new(fake, cfg);
    let runner = Runner {
        steps: Some(&steps),
        config: cfg,
        dry_run,
        ..env.runner(&tmux, &clock, &QuietHost)
    };
    let (mut session, _) = PollSession::load(cfg, dry_run, 1_796_126_400.0);
    let summary = runner.run_once(&mut session)?;
    Ok(summary
        .new
        .iter()
        .map(|a| (a.kind.clone(), a.fingerprint.clone(), a.detail.clone()))
        .collect())
}

/// The ten steps split in two, in `STEPS` order, no overlap; the cycle starts
/// the script once, told to skip exactly the Rust steps. #12301 wire-3c: the
/// Rust steps are no longer a prefix; `factory_overdue` alone is Python, and
/// the shadow tap names only Python steps.
#[test]
fn each_step_runs_once_rust_or_python() -> TestResult {
    let in_order: Vec<&str> = STEPS
        .iter()
        .copied()
        .filter(|s| RUST_STEPS.contains(s))
        .collect();
    assert_eq!(in_order, RUST_STEPS, "the Rust steps keep STEPS order");
    let py = python_steps();
    assert_eq!(py, ["factory_overdue"]);
    assert!(py.iter().all(|s| !RUST_STEPS.contains(s)));
    assert!(
        SHADOW_TAP.iter().all(|s| py.contains(s)),
        "the tap never replaces the live Python run"
    );
    // #12301 wire-3b: every step is named exactly once across the two halves.
    for step in STEPS {
        let n = RUST_STEPS.iter().filter(|s| **s == step).count()
            + py.iter().filter(|s| **s == step).count();
        assert_eq!(n, 1, "{step} runs once per cycle");
    }
    assert!(
        PY_ONLY.contains("x[0] not in skip"),
        "the filter is by step name"
    );
    assert!(PY_ONLY.contains("m.main(sys.argv[3:])"));
    let env = Env::new(&[])?;
    with_script(&env)?;
    let fake = FakeShim::default();
    one_cycle(&env, &env.config, &fake, false)?;
    let calls = fake.shim_calls();
    assert_eq!(calls.len(), 1, "one Python run per cycle: {calls:?}");
    let argv = &calls[0];
    assert_eq!(argv[1], "-c");
    assert_eq!(argv[2], PY_ONLY);
    assert!(
        argv[3].ends_with("scripts/fleet-poll-ledger.py"),
        "{argv:?}"
    );
    assert_eq!(argv[4], RUST_STEPS.join(","), "Python skips the Rust steps");
    assert!(argv.iter().any(|a| a == "--state") && argv.iter().any(|a| a == "--now"));
    Ok(())
}

/// A stub `fleet-poll-ledger.py` in the live script's shape: `steps(now,
/// state, shadow)` returns `(name, call)` pairs in `fleet-poll.cycle` order;
/// `main` runs them and prints the names that ran and its argv.
const STUB: &str = r#"import json, sys


def steps(now, state, shadow):
    dry = bool(shadow)
    return [
        ("il_cron", lambda: []),
        ("share_request", lambda: []),
        ("reminder", lambda: []),
        ("ctx_watch", lambda: []),
        ("run_dashboard_updates", lambda: []),
        ("stale_tasks", lambda: []),
        ("factory_overdue", lambda: []),
        ("morning_brief", lambda: []),
        ("dream", lambda: []),
        ("exited_step", lambda: []),
    ]


def main(argv=None):
    ran = []
    for name, call in steps(0.0, {}, None):
        call()
        ran.append(name)
    json.dump({"ran": ran, "argv": argv}, sys.stdout)
    return 0
"#;

/// Runs the real [`PY_ONLY`] under python3 over [`STUB`], skipping `skip`.
fn run_py_only(skip: &str) -> TestResult<Output> {
    let dir = tempfile::tempdir()?;
    let script = dir.path().join("fleet-poll-ledger.py");
    fs::write(&script, STUB)?;
    Command::new("python3")
        .arg("-c")
        .arg(PY_ONLY)
        .arg(&script)
        .arg(skip)
        .args(["--now", "1"])
        .output()
        .map_err(|e| format!("python3 is required (CI and the build host carry it): {e}").into())
}

/// With the Rust names all in the list, the script's `main` sees only the
/// Python steps, and the shim's own argv.
#[test]
fn py_only_runs_only_the_python_steps() -> TestResult {
    let out = run_py_only(&RUST_STEPS.join(","))?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr: {stderr}");
    let v: Value = serde_json::from_slice(&out.stdout)?;
    let ran: Vec<&str> = v["ran"]
        .as_array()
        .ok_or("ran")?
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(ran, python_steps());
    // #12301 wire-3c: the remainder no longer runs the daily and exited steps.
    for gone in ["morning_brief", "dream", "exited_step"] {
        assert!(!ran.contains(&gone), "{gone} ran in Python: {ran:?}");
    }
    assert_eq!(ran, ["factory_overdue"]);
    assert_eq!(v["argv"], serde_json::json!(["--now", "1"]));
    Ok(())
}

/// A Rust step name the script lacks (a rename) stops the run before any
/// step: exit 1, the missing name on stderr, nothing on stdout.
#[test]
fn py_only_refuses_an_unknown_rust_step() -> TestResult {
    let out = run_py_only("il_cron,share_request,reminder,ctx_watcher")?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "stderr: {stderr}");
    assert!(stderr.contains("ctx_watcher"), "stderr: {stderr}");
    assert!(
        !stderr.contains("il_cron"),
        "only the missing name: {stderr}"
    );
    assert!(out.stdout.is_empty(), "no step ran");
    Ok(())
}

/// Records each step the Rust half asks for.
#[derive(Default)]
struct Recording {
    called: Vec<&'static str>,
    logged: Vec<String>,
}

impl Recording {
    fn hit(&mut self, step: &'static str) -> Alerts {
        self.called.push(step);
        if step == "share_request" {
            return Err(Raised {
                class: "OSError".to_owned(),
                message: "disk gone".to_owned(),
            });
        }
        let a = format!(
            "{{\"ts\": \"t\", \"session\": \"\", \"pane\": \"\", \"kind\": \"{step}\", \
             \"fingerprint\": \"f\", \"detail\": \"d\", \"display\": \"x\"}}"
        );
        Ok(vec![Json::parse(&a).map_err(|e| Raised {
            class: "ValueError".to_owned(),
            message: e,
        })?])
    }
}

impl FleetPoll for Recording {
    fn il_cron_alerts(&mut self, _: f64, _: bool) -> Alerts {
        self.hit("il_cron")
    }
    fn share_request_alerts(&mut self, _: f64, _: bool) -> Alerts {
        self.hit("share_request")
    }
    fn reminder_alerts(&mut self, _: f64, _: bool) -> Alerts {
        self.hit("reminder")
    }
    fn ctx_watch_alerts(&mut self, _: f64, _: bool) -> Alerts {
        self.hit("ctx_watch")
    }
    fn run_dashboard_updates(&mut self) -> Result<(), Raised> {
        self.hit("run_dashboard_updates").map(|_| ())
    }
    fn stale_task_alerts(&mut self, _: f64) -> Alerts {
        self.hit("stale_tasks")
    }
    fn factory_overdue_alerts(&mut self, _: f64, _: bool) -> Result<Factory, Raised> {
        self.hit("factory_overdue").map(|alerts| Factory {
            alerts,
            checked: None,
        })
    }
    fn morning_brief_alerts(&mut self, _: &mut Json, _: f64) -> Alerts {
        self.hit("morning_brief")
    }
    fn dream_alerts(&mut self, _: &mut Json, _: f64) -> Alerts {
        self.hit("dream")
    }
    fn list_panes(&mut self) -> Result<Json, Raised> {
        self.called.push("list_panes");
        Ok(Json::Arr(Vec::new()))
    }
    fn exited_step(&mut self, _: &mut Json, _: &Json, _: f64, _: bool) -> Alerts {
        self.hit("exited_step")
    }
    fn take_logged(&mut self) -> Vec<String> {
        Vec::new()
    }
    fn log(&mut self, msg: &str) -> Result<(), Raised> {
        self.logged.push(msg.to_owned());
        Ok(())
    }
    fn set_log_path(&mut self, _: &str) {}
    fn state_path(&self) -> String {
        String::new()
    }
}

/// The Rust half asks for the Rust steps only, in order; a raising step is
/// one `ledger_shim` failing alert naming it and the steps after it still run.
/// #12301 wire-3c: a live run never reaches the shadow tap and logs no step
/// line; a shadow run logs one per Rust step.
#[test]
fn rust_part_calls_only_the_rust_steps() -> TestResult {
    let env = Env::new(&[])?;
    let mut rec = Recording::default();
    let run = run_rust_steps(&mut rec, &env.config, 1_796_126_400.0);
    // `exited_step` lists the panes first, as the script's call does.
    let mut want: Vec<&str> = RUST_STEPS.to_vec();
    want.insert(want.len() - 1, "list_panes");
    assert_eq!(rec.called, want);
    assert!(!rec.called.contains(&"factory_overdue"), "no tap live");
    let kinds: Vec<&str> = run.alerts.iter().map(|a| a.kind.as_str()).collect();
    // #12301 wire-3b: stale_tasks is a Rust step now; the ingest raises no alert.
    assert_eq!(
        kinds,
        [
            "il_cron",
            "reminder",
            "ctx_watch",
            "stale_tasks",
            "morning_brief",
            "dream",
            "exited_step"
        ]
    );
    // #12301: a live run logs no step line and no tap line.
    assert!(
        !rec.logged.iter().any(|l| l.starts_with("ledger-step ")),
        "{:?}",
        rec.logged
    );
    assert!(!rec.logged.iter().any(|l| l.starts_with("ledger-tap")));
    // A shadow run logs one step line per Rust step, in order.
    let mut cfg = env.config.clone();
    cfg.shadow = true;
    let mut shadow = Recording::default();
    run_rust_steps(&mut shadow, &cfg, 1_796_126_400.0);
    let steps: Vec<&str> = shadow
        .logged
        .iter()
        .filter_map(|l| l.strip_prefix("ledger-step "))
        .collect();
    assert_eq!(steps.len(), RUST_STEPS.len(), "{:?}", shadow.logged);
    assert_eq!(steps[1], "share_request alerts=0 state_changed=");
    assert_eq!(steps[6], "morning_brief alerts=1 state_changed=");
    let failing: Vec<(&str, &str)> = run
        .failing
        .iter()
        .map(|a| (a.kind.as_str(), a.fingerprint.as_str()))
        .collect();
    assert_eq!(failing, [(SHIM_ALERT, "step-share_request")]);
    assert!(run.failing[0].detail.contains("share_request failed"));
    assert_eq!(run.failing[0].session, env.config.supervisor);
    assert!(run.state.is_empty(), "no step moved a poll-state key");
    assert!(
        rec.logged
            .iter()
            .any(|l| l.contains("share_request ERROR OSError"))
    );
    Ok(())
}

/// A shadow cycle: the reminders due and the il-cron job due raise their
/// alerts, but no ledger, cron state or debounce file is written, the job
/// is not started, and the only child is the Python remainder in shadow.
#[test]
fn shadow_cycle_writes_no_ledger_and_starts_no_job() -> TestResult {
    let env = Env::new(&[])?;
    with_script(&env)?;
    let golden: Value = serde_json::from_str(&fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ledger_steps/golden.json"),
    )?)?;
    let fires = golden["cases"]
        .as_array()
        .and_then(|c| c.iter().find(|c| c["name"] == "reminder-fires"))
        .ok_or("reminder-fires case")?;
    let root = env.root();
    for (rel, text) in fires["files"].as_object().ok_or("files")? {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().ok_or("parent")?)?;
        fs::write(&p, text.as_str().ok_or("text")?)?;
    }
    let marker = root.join("job-ran");
    let sched = serde_json::json!({"sessions": [], "jobs": [{"name": "touch", "due": "2026-11-30T00:00Z",
        "every": "1d", "command": format!("/bin/sh -c 'touch {}'", marker.display())}]});
    fs::create_dir_all(root.join("local"))?;
    fs::write(root.join("local/il-schedule.json"), sched.to_string())?;
    let cron = root.join("inbox/il-cron-state.json");
    fs::write(&cron, "{\"last_cycle\": 0}")?;
    let il = root.join("local/il/.trusty-mpm/datg");
    let before: Vec<Vec<u8>> = ["state.json", "log.jsonl"]
        .iter()
        .map(|f| fs::read(il.join(f)))
        .collect::<Result<_, _>>()?;
    let mut cfg: Config = env.config.clone();
    cfg.shadow = true;
    cfg.dry_run_state = Some(root.join("inbox/shadow-own/dry-run-state.json"));
    let fake = FakeShim::default();
    let new = one_cycle(&env, &cfg, &fake, true)?;
    let reminders = new.iter().filter(|(k, _, _)| k == "reminder").count();
    assert_eq!(reminders, 2, "{new:?}");
    let after: Vec<Vec<u8>> = ["state.json", "log.jsonl"]
        .iter()
        .map(|f| fs::read(il.join(f)))
        .collect::<Result<_, _>>()?;
    assert_eq!(after, before, "a shadow run writes no ledger");
    assert!(
        !il.join(".lock").exists(),
        "a shadow run takes no ledger lock"
    );
    assert_eq!(fs::read_to_string(&cron)?, "{\"last_cycle\": 0}");
    assert!(!marker.exists(), "a shadow run starts no il-cron job");
    assert!(!root.join("inbox/ctx-watch-state.json").exists());
    let calls = fake.calls.borrow().clone();
    assert_eq!(calls.len(), 1, "only the Python remainder: {calls:?}");
    assert!(calls[0].iter().any(|a| a == "--shadow"), "{calls:?}");
    Ok(())
}
