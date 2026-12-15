//! #12301 wire-3b: the dashboard ledger steps in the cycle: fail open, and a
//! shadow run writes no dashboard.
//!
//! A cycle over a tempdir root; a fake runner answers `fleet-poll-ledger.py`
//! for the Python steps with one `dream` alert. With the host steps off, the
//! dashboard steps read no variable, so the store is `<root>/local/owner-queue`;
//! with them on, the host's environment seam names the store.
//! This file uses only API the base (`28fccea8c5`) has, so it builds there:
//! at the base `stale_tasks` runs in the (fake) Python remainder, so no
//! `ledger_shim` alert names it and `failed_dashboard_step_alerts_and_the_cycle_goes_on`
//! fails.

mod cycle_support;

use std::cell::RefCell;
use std::fs;
use std::io;
use std::path::Path;
use std::time::Duration;

use cycle_support::{Env, QuietHost, TestResult, fleet, screen};
use trusty_architect::FakeClock;
use trusty_architect::il::json::Json;
use trusty_architect::poller::host_steps::{HostPaths, HostSteps};
use trusty_architect::poller::steps::scripts::{ChildOutput, ScriptSteps, Subprocess};
use trusty_architect::poller::{Config, PollSession, Runner, load_state};

const NOW: f64 = 1_796_126_400.0;

const OK_OUT: &str = r#"{"alerts": [{"ts": "2026-12-01T12:00:00Z", "session": "", "pane": "", "kind": "dream", "fingerprint": "dream|2026-12-01", "detail": "d", "display": "[dashboard]: dream pass due"}], "state": {}}"#;

/// Answers the ledger script with [`OK_OUT`]; records every argv.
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
        let shim = argv.iter().any(|a| a.ends_with("fleet-poll-ledger.py"));
        Ok(ChildOutput {
            code: Some(0),
            stdout: if shim {
                OK_OUT.to_owned()
            } else {
                String::new()
            },
            stderr: String::new(),
        })
    }
}

/// `(kind, fingerprint, detail)` of the cycle's new alerts.
type Found = Vec<(String, String, String)>;

fn one_cycle(env: &Env, cfg: &Config, fake: &FakeShim, dry_run: bool) -> TestResult<Found> {
    cycle_with(env, cfg, &ScriptSteps::new(fake, cfg), dry_run)
}

/// [`one_cycle`] over the caller's `steps`.
fn cycle_with(
    env: &Env,
    cfg: &Config,
    steps: &ScriptSteps<'_>,
    dry_run: bool,
) -> TestResult<Found> {
    fs::create_dir_all(env.root().join("scripts"))?;
    fs::write(env.root().join("scripts/fleet-poll-ledger.py"), "")?;
    let tmux = fleet(&[("tm-a", "%2", "claude")], &screen(10));
    let clock = FakeClock::new(NOW);
    let runner = Runner {
        steps: Some(steps),
        config: cfg,
        dry_run,
        ..env.runner(&tmux, &clock, &QuietHost)
    };
    let (mut session, _) = PollSession::load(cfg, dry_run, NOW);
    let summary = runner.run_once(&mut session)?;
    Ok(summary
        .new
        .iter()
        .map(|a| (a.kind.clone(), a.fingerprint.clone(), a.detail.clone()))
        .collect())
}

/// One open task item the ingest would extend and the stale step would list.
const TASK: &str = r#"{"kind": "task", "task": "ar-T24", "status": "open", "title": "Ship the thing", "session": "tm-a", "created": "2026-11-20T10:00:00Z", "version": 3}"#;
/// A task note for `ar-T24`, inside the ingest window at any wall clock after 2026.
const NOTE: &str = "{\"ts\": \"2099-01-01T00:00:00Z\", \"task\": \"ar-T24\", \"by\": \"architect\", \"text\": \"Cut the branch.\"}\n";

/// A store the stale step cannot read: it fails, alone, and the cycle goes
/// on. The share step and the Python remainder still raise their alerts,
/// one `ledger_shim` failing alert names `stale_tasks`, and the store is
/// left as it was (the failed step advances nothing).
#[test]
fn failed_dashboard_step_alerts_and_the_cycle_goes_on() -> TestResult {
    let env = Env::new(&[])?;
    let root = env.root();
    let queue = "{\"id\": \"sr-1\", \"target\": \"slack\", \"mb_id\": \"MB0001\", \
                 \"title\": \"First brief\", \"status\": \"queued\"}\n";
    fs::write(env.config.inbox.join("share-requests.jsonl"), queue)?;
    let items = root.join("local/owner-queue/items");
    fs::create_dir_all(&items)?;
    fs::write(items.join("T01.json"), "not json")?;
    let fake = FakeShim::default();
    let new = one_cycle(&env, &env.config, &fake, false)?;
    let has = |kind: &str, fp: &str| new.iter().any(|(k, f, _)| k == kind && f == fp);
    assert!(has("share_request", "sr-1"), "{new:#?}");
    assert!(has("dream", "dream|2026-12-01"), "{new:#?}");
    let shim: Vec<_> = new.iter().filter(|(k, _, _)| k == "ledger_shim").collect();
    let stale: Vec<_> = shim
        .iter()
        .filter(|(_, f, _)| f.contains("stale_tasks"))
        .collect();
    assert_eq!(
        stale.len(),
        1,
        "one failing alert names the step: {shim:#?}"
    );
    assert!(stale[0].2.contains("stale_tasks failed"), "{stale:#?}");
    assert!(stale[0].2.contains("StoreError"), "{stale:#?}");
    for other in ["run_dashboard_updates", "share_request"] {
        assert!(
            !shim.iter().any(|(_, f, _)| f.contains(other)),
            "{other} did not fail: {shim:#?}"
        );
    }
    assert_eq!(fs::read_to_string(items.join("T01.json"))?, "not json");
    assert_eq!(fs::read_dir(&items)?.count(), 1, "the store gained no file");
    let shim_runs = fake
        .calls
        .borrow()
        .iter()
        .filter(|a| a.iter().any(|s| s.ends_with("fleet-poll-ledger.py")))
        .count();
    assert_eq!(shim_runs, 1, "the Python steps still ran");
    let (state, err) = load_state(&env.state_path());
    assert!(err.is_none(), "{err:?}");
    assert!(
        state.other["push"]
            .as_object()
            .is_some_and(|p| p.keys().any(|k| k.contains("stale_tasks"))),
        "the failure is in the failing set: {:?}",
        state.other.get("push")
    );
    Ok(())
}

/// A shadow cycle: the stale step reads the store and alerts, but the ingest
/// does not run, so the task item keeps its bytes though a note is due; the
/// only child is the Python remainder, in shadow.
#[test]
fn shadow_cycle_writes_no_dashboard() -> TestResult {
    let env = Env::new(&[])?;
    let root = env.root();
    let items = root.join("local/owner-queue/items");
    fs::create_dir_all(&items)?;
    fs::write(items.join("T01.json"), TASK)?;
    fs::write(env.config.inbox.join("task-notes.jsonl"), NOTE)?;
    let mut cfg: Config = env.config.clone();
    cfg.shadow = true;
    cfg.dry_run_state = Some(root.join("inbox/shadow-own/dry-run-state.json"));
    let fake = FakeShim::default();
    let new = one_cycle(&env, &cfg, &fake, true)?;
    assert!(
        new.iter().any(|(k, _, _)| k == "stale_tasks"),
        "the stale step reads in shadow: {new:#?}"
    );
    assert_eq!(fs::read_to_string(items.join("T01.json"))?, TASK);
    assert_eq!(fs::read_dir(&items)?.count(), 1, "the store gained no file");
    assert!(
        !root.join("local/owner-queue/.lock").exists(),
        "a shadow run takes no store lock"
    );
    let shim: Vec<_> = new
        .iter()
        .filter(|(k, f, _)| {
            k == "ledger_shim" && (f.contains("stale_tasks") || f.contains("dashboard"))
        })
        .collect();
    assert!(shim.is_empty(), "{shim:#?}");
    let calls = fake.calls.borrow().clone();
    assert_eq!(calls.len(), 1, "only the Python remainder: {calls:?}");
    assert!(calls[0].iter().any(|a| a == "--shadow"), "{calls:?}");
    Ok(())
}

/// The same world in a live cycle: the ingest writes the note onto the item,
/// so the shadow test's unchanged bytes are the shadow run's doing.
#[test]
fn live_cycle_ingests_the_note() -> TestResult {
    let env = Env::new(&[])?;
    let items = env.root().join("local/owner-queue/items");
    fs::create_dir_all(&items)?;
    fs::write(items.join("T01.json"), TASK)?;
    fs::write(env.config.inbox.join("task-notes.jsonl"), NOTE)?;
    let fake = FakeShim::default();
    one_cycle(&env, &env.config, &fake, false)?;
    let after = fs::read_to_string(items.join("T01.json"))?;
    assert!(after.contains("Cut the branch."), "{after}");
    Ok(())
}

fn no_read(_: &Path) -> Result<Json, String> {
    Err("RuntimeError".to_owned())
}

fn no_sleep(_: u32) {}

/// #12301: with the host steps on, the dashboard steps read the host's
/// environment seam. It names `DASHBOARD_ROOT=<root>/other-store`, so the
/// ingest writes the note there and leaves `<root>/local/owner-queue` as it
/// was. Fails if the cycle hands the dashboard steps no variables.
#[test]
fn host_env_dashboard_root_moves_the_store() -> TestResult {
    let env = Env::new(&[])?;
    let root = env.root();
    let other = root.join("other-store/items");
    let local = root.join("local/owner-queue/items");
    for dir in [&other, &local] {
        fs::create_dir_all(dir)?;
        fs::write(dir.join("T01.json"), TASK)?;
    }
    fs::write(env.config.inbox.join("task-notes.jsonl"), NOTE)?;
    let store = root.join("other-store").to_string_lossy().into_owned();
    let host_env = move |k: &str| (k == "DASHBOARD_ROOT").then(|| store.clone());
    let mut paths = HostPaths::resolve(root, root, &host_env);
    paths.gh_logdir = Ok(root.join("logs"));
    paths.gh_accounts = Ok(Vec::new());
    paths.tailscale_cli = "/ts".to_owned();
    let fake = FakeShim::default();
    let host = HostSteps {
        run: &fake,
        gh_reader: &no_read,
        sleep: &no_sleep,
        env: &host_env,
        paths,
    };
    let steps = ScriptSteps::new(&fake, &env.config).with_host(host);
    cycle_with(&env, &env.config, &steps, false)?;
    let moved = fs::read_to_string(other.join("T01.json"))?;
    assert!(moved.contains("Cut the branch."), "{moved}");
    assert_eq!(fs::read_to_string(local.join("T01.json"))?, TASK);
    assert_eq!(
        fs::read_dir(&local)?.count(),
        1,
        "the local store gained no item"
    );
    Ok(())
}
