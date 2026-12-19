//! #12301 wire-3: the cycle's ledger step runs each of the ten steps once, in
//! Rust, and starts no ledger script.
//!
//! Every path is a tempdir. The steps run for real over the tempdir root.
//! `failed_rust_step_alerts_and_the_cycle_goes_on` lives in
//! `tests/ledger_step_fail_open.rs` (it builds against the base too).

mod cycle_support;

use std::cell::RefCell;
use std::fs;
use std::io;
use std::path::Path;
use std::time::Duration;

use cycle_support::{Env, QuietHost, TestResult, fleet, screen};
use serde_json::Value;
use trusty_architect::FakeClock;
use trusty_architect::il::Json;
use trusty_architect::poller::steps::ledger_cycle::{RUST_STEPS, SHADOW_TAP, run_rust_steps};
use trusty_architect::poller::steps::ledger_run::{Alerts, Factory, FleetPoll, Raised, STEPS};
use trusty_architect::poller::steps::ledger_shim::SHIM_ALERT;
use trusty_architect::poller::steps::scripts::{ChildOutput, ScriptSteps, Subprocess};
use trusty_architect::poller::{Config, PollSession, Runner};

/// Records every argv; each child exits 0 with no output.
#[derive(Default)]
struct FakeShim {
    calls: RefCell<Vec<Vec<String>>>,
}

impl Subprocess for FakeShim {
    fn spawn_detached(&self, argv: &[String], _: Option<&Path>) -> io::Result<u32> {
        self.calls.borrow_mut().push(argv.to_vec());
        Ok(1)
    }
    fn output(&self, argv: &[String], _: Duration) -> io::Result<ChildOutput> {
        self.calls.borrow_mut().push(argv.to_vec());
        Ok(ChildOutput {
            code: Some(0),
            ..ChildOutput::default()
        })
    }
}

/// The ledger script is there to run, so a child list without it is a choice.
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

/// All ten steps run in Rust in `STEPS` order, the shadow tap is one of them,
/// and neither a live nor a shadow cycle starts the ledger script: run live,
/// it would type factory cues next to the Rust step. Red on d377b0ad16.
#[test]
fn every_step_runs_once_in_rust() -> TestResult {
    assert_eq!(RUST_STEPS, STEPS);
    assert_eq!(SHADOW_TAP, ["factory_overdue"]);
    for shadow in [false, true] {
        let env = Env::new(&[])?;
        with_script(&env)?;
        let mut cfg = env.config.clone();
        cfg.shadow = shadow;
        cfg.dry_run_state = shadow.then(|| env.root().join("inbox/shadow-own/dry-run-state.json"));
        let fake = FakeShim::default();
        one_cycle(&env, &cfg, &fake, shadow)?;
        let calls = fake.calls.borrow();
        assert!(
            !calls
                .iter()
                .flatten()
                .any(|a| a.contains("fleet-poll-ledger")),
            "shadow {shadow}: {calls:?}"
        );
    }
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

/// The steps run in order; a raising step is
/// one `ledger_shim` failing alert naming it and the steps after it still run.
/// #12301: a live run logs no step line and no tap line; a shadow run logs one
/// step line per step but the tap's, and runs the tap last.
#[test]
fn rust_part_calls_only_the_rust_steps() -> TestResult {
    let env = Env::new(&[])?;
    let mut rec = Recording::default();
    let run = run_rust_steps(&mut rec, &env.config, 1_796_126_400.0);
    // `exited_step` lists the panes first, as the script's call does.
    let mut want: Vec<&str> = RUST_STEPS.to_vec();
    want.insert(want.len() - 1, "list_panes");
    assert_eq!(rec.called, want);
    let kinds: Vec<&str> = run.alerts.iter().map(|a| a.kind.as_str()).collect();
    // #12301 wire-3b: stale_tasks is a Rust step now; the ingest raises no alert.
    assert_eq!(
        kinds,
        [
            "il_cron",
            "reminder",
            "ctx_watch",
            "stale_tasks",
            "factory_overdue",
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
    assert_eq!(steps.len(), RUST_STEPS.len() - 1, "{:?}", shadow.logged);
    assert_eq!(shadow.called.last(), Some(&"factory_overdue"));
    let taps = shadow.called.iter().filter(|s| **s == "factory_overdue");
    assert_eq!(taps.count(), 1, "the tap replaces the step in the loop");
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
/// is not started, and no child runs.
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
    assert!(calls.is_empty(), "{calls:?}");
    Ok(())
}
