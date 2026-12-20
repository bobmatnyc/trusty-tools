//! #11540, #12301: the ledger step's cadence and its failures in the cycle.
//!
//! Every path is a tempdir. A corrupt Intent Ledger makes the `reminder` step
//! fail in each run; the live factory step stamps `factory-check.json` with
//! the cycle's time, which counts the runs.

mod cycle_support;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use cycle_support::{Env, QuietHost, TestResult, fleet, screen};
use serde_json::{Value, json};
use trusty_architect::poller::steps::ledger_shim::SHIM_ALERT;
use trusty_architect::poller::steps::scripts::{ChildOutput, ScriptSteps, Subprocess};
use trusty_architect::poller::{Config, PollSession, Runner, load_state};
use trusty_architect::{Clock, FakeClock};

/// 2026-12-01T12:00:00Z.
const NOW: f64 = 1_796_126_400.0;

/// Every child exits 0 with no output.
struct Quiet;

impl Subprocess for Quiet {
    fn spawn_detached(&self, _: &[String], _: Option<&Path>) -> io::Result<u32> {
        Ok(1)
    }
    fn output(&self, _: &[String], _: Duration) -> io::Result<ChildOutput> {
        Ok(ChildOutput {
            code: Some(0),
            ..ChildOutput::default()
        })
    }
}

/// #9779 review: ten cycles 15 s apart (a busy `serve`) run the ledger step
/// once per 60 s, and a failing step's alert stays in the `push` book (the
/// failing set) across the cycles that skip it. Red against a cycle that runs
/// the steps every time, or one that drops the carried failures.
#[test]
fn ledger_step_runs_once_per_cadence_across_fast_cycles() -> TestResult {
    let env = Env::new(&[])?;
    let il = env.root().join("local/il/.trusty-mpm/datg");
    fs::create_dir_all(&il)?;
    fs::write(il.join("state.json"), "{\"code\": \"ab\"}")?;
    let tmux = fleet(&[("tm-a", "%2", "claude")], &screen(10));
    let clock = FakeClock::new(NOW);
    let steps = ScriptSteps::new(&Quiet, &env.config);
    let runner = Runner {
        steps: Some(&steps),
        ..env.runner(&tmux, &clock, &QuietHost)
    };
    let (mut session, _) = PollSession::load(&env.config, false, NOW);
    let mut ran = Vec::new();
    for _ in 0..10 {
        let summary = runner.run_once(&mut session)?;
        let raised = summary.new.iter().any(|a| a.kind == SHIM_ALERT);
        assert_eq!(raised, ran.is_empty(), "raised once, in the first cycle");
        let stamp = fs::read_to_string(env.config.inbox.join("factory-check.json"))?;
        let stamp: Value = serde_json::from_str(&stamp)?;
        if stamp["ts"] == json!(clock.now_unix()) {
            ran.push(clock.now_unix() - NOW);
        }
        let (state, _) = load_state(&env.state_path());
        assert!(
            state.other["push"]
                .get("ledger_shim:step-reminder")
                .is_some(),
            "open across skipped cycles: {:?}",
            state.other.get("push")
        );
        clock.sleep(Duration::from_secs(15));
    }
    assert_eq!(ran, [0.0, 60.0, 120.0]);
    Ok(())
}

/// MB1595 fix round (criterion 5): the scheduler's shadow argv
/// `poll --dry-run --shadow` runs the ledger step over the dry run's own
/// state (its `dream` mark keeps the dream quiet); a plain `--dry-run` runs
/// none.
#[test]
fn dry_run_shadow_cycle_runs_the_ledger_step() -> TestResult {
    let env = Env::new(&[])?;
    let root = env.root();
    let meta = root.join("local/owner-queue/meta");
    fs::create_dir_all(&meta)?;
    fs::write(meta.join("settings.json"), r#"{"version": 1, "tz": "UTC"}"#)?;
    let queue = "{\"id\": \"sr-1\", \"target\": \"slack\", \"mb_id\": \"MB0001\", \
                 \"title\": \"First brief\", \"status\": \"queued\"}\n";
    fs::write(env.config.inbox.join("share-requests.jsonl"), queue)?;
    let dry_state = env.config.inbox.join("shadow-own/dry-run-state.json");
    fs::create_dir_all(env.config.inbox.join("shadow-own"))?;
    let run = |shadow: bool, own: &str| -> TestResult<Vec<String>> {
        fs::write(&dry_state, own)?;
        let tmux = fleet(&[("tm-a", "%2", "claude")], &screen(10));
        let clock = FakeClock::new(NOW);
        let mut cfg: Config = env.config.clone();
        cfg.shadow = shadow;
        cfg.dry_run_state = Some(dry_state.clone());
        let steps = ScriptSteps::new(&Quiet, &cfg);
        let runner = Runner {
            steps: Some(&steps),
            config: &cfg,
            dry_run: true,
            ..env.runner(&tmux, &clock, &QuietHost)
        };
        let (mut session, _) = PollSession::load(&cfg, true, NOW);
        let summary = runner.run_once(&mut session)?;
        Ok(summary
            .new
            .iter()
            .map(|a| a.kind.clone())
            .filter(|k| k == "share_request" || k == "dream")
            .collect())
    };
    let marked = r#"{"dream": {"last": "2026-12-01"}}"#;
    assert_eq!(run(true, "{}")?, ["share_request", "dream"]);
    assert_eq!(run(true, marked)?, ["share_request"]);
    assert!(run(false, "{}")?.is_empty(), "a plain dry run runs no step");
    Ok(())
}

/// Every `.rs` file under `dir`.
fn sources(dir: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
    for e in fs::read_dir(dir)? {
        let p = e?.path();
        if p.is_dir() {
            sources(&p, out)?;
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
    Ok(())
}

/// #12301 wire-3f: no code names the ledger script (which types factory cues
/// when run live) but its port's argparse `prog`. Red on d377b0ad16, where
/// `ledger_shim` started it.
#[test]
fn no_source_starts_the_ledger_script() -> TestResult {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    sources(&src, &mut files)?;
    assert!(files.len() > 50, "the walk found the sources");
    let mut named = Vec::new();
    for p in files {
        let text = fs::read_to_string(&p)?;
        let code = |l: &&str| !l.trim_start().starts_with("//");
        for l in text.lines().filter(code) {
            if l.contains("fleet-poll-ledger.py") {
                named.push((p.clone(), l.trim().to_owned()));
            }
        }
    }
    let prog = r#"pub const PROG: &str = "fleet-poll-ledger.py";"#;
    let port = src.join("poller/steps/ledger_run.rs");
    assert_eq!(named, [(port, prog.to_owned())]);
    Ok(())
}
