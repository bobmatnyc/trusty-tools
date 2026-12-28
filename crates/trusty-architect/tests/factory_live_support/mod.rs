//! #12301 wire-3f: a tempdir root where a live factory cue is due, and one
//! run of the live factory step over it. Nothing here starts the real
//! `relay.sh` or tmux; each test gives the runner and a scripted tmux.
#![allow(dead_code)]

use std::fs;
use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};
use trusty_architect::ctxwatch::cli::live_pid;
use trusty_architect::il::Json;
use trusty_architect::poller::Config;
use trusty_architect::poller::steps::ledger_dash::DashDeps;
use trusty_architect::poller::steps::ledger_factory_live::FactoryLive;
use trusty_architect::poller::steps::ledger_fleet::{LedgerDeps, RustFleetPoll};
use trusty_architect::poller::steps::ledger_run::run_steps;
use trusty_architect::poller::steps::scripts::Subprocess;
use trusty_architect::sched::Layout;
use trusty_architect::{FakeClock, ScriptedTmux};

use crate::cycle_support::{TestResult, config_at};

/// 2026-11-30T08:00:00Z.
pub const NOW: f64 = 1_796_025_600.0;

/// A finished turn over an empty input box.
pub fn idle_screen() -> String {
    let rule = "─".repeat(80);
    format!("⏺ The run is done.\n\n{rule}\n❯\u{a0}\n{rule}\n  ctx 10%\n")
}

/// Every session's pane is idle and the Python poller's session is absent.
pub fn tmux() -> ScriptedTmux {
    ScriptedTmux::new()
        .fallback("capture-pane", &idle_screen())
        .fallback("list-sessions", "pm-beta\npm-gamma\n")
        .fallback("list-panes", "")
}

/// An open factory task of `session`, due 2026-11-29 10:00Z.
///
/// Why: `dashboard-db.py` refuses any write to an open task without `goal`, `projects` or progress (#12294).
/// What: every field `items.schema.json` requires. The empty `actions` reads as the common ones.
/// Test: `python_and_the_live_factory_step_share_a_store_copy`.
pub fn put_item(root: &Path, id: &str, session: &str) -> TestResult {
    let doc = json!({
        "version": 1, "kind": "task", "status": "open",
        "title": format!("{session}: factory run"), "session": session, "rank": 0,
        "goal": "G01", "projects": ["architect"],
        "created": "2026-11-28T10:00:00Z", "updated": "2026-11-28T10:00:00Z",
        "progress": {"pct": 0, "estimated_at": "2026-11-28T10:00:00Z"},
        "factory": {
            "session": session, "actions": [], "cadence": "daily",
            "last_run_at": "2026-11-28T10:00:00Z", "next_due": "2026-11-29T10:00:00Z",
        },
    });
    let dir = root.join("local/owner-queue/items");
    fs::create_dir_all(&dir)?;
    fs::write(dir.join(format!("{id}.json")), doc.to_string())?;
    Ok(())
}

/// `local/architect.json` with the owner label every cue needs.
fn put_owner(root: &Path) -> TestResult {
    fs::create_dir_all(root.join("local"))?;
    fs::write(
        root.join("local/architect.json"),
        r#"{"owner_name": "Owner"}"#,
    )?;
    Ok(())
}

/// Writes `cutover.json` with `mode`.
pub fn set_mode(root: &Path, mode: &str) -> TestResult {
    let path = Layout::new(root, root).cutover();
    fs::create_dir_all(path.parent().ok_or("marker dir")?)?;
    fs::write(path, json!({"mode": mode, "at": "x"}).to_string())?;
    Ok(())
}

/// `pm-beta`'s cue is due, the mode is live, the band is open and `relay`
/// is the text of `scripts/relay.sh`.
pub fn world(root: &Path, relay: &str) -> TestResult {
    let cfg = config_at(root, &[])?;
    fs::create_dir_all(&cfg.inbox)?;
    fs::write(cfg.state(), r#"{"band": "open"}"#)?;
    fs::create_dir_all(root.join("scripts"))?;
    fs::write(root.join("scripts/relay.sh"), relay)?;
    put_owner(root)?;
    set_mode(root, "live")?;
    put_item(root, "T05", "pm-beta")
}

/// What one live factory step gave.
#[derive(Debug)]
pub struct Step {
    /// `(kind, fingerprint, detail)` per alert.
    pub alerts: Vec<(String, String, String)>,
    /// The step's log lines.
    pub log: Vec<String>,
    /// The step counted as failed (one `ledger_shim` alert in a cycle).
    pub failed: bool,
}

impl Step {
    pub fn kinds(&self) -> Vec<&str> {
        self.alerts.iter().map(|a| a.0.as_str()).collect()
    }

    pub fn logged(&self, text: &str) -> bool {
        self.log.iter().any(|l| l.contains(text))
    }
}

/// One live factory step at `now` over `cfg`, with `vars` as the environment.
pub fn step_with(
    root: &Path,
    cfg: &Config,
    runner: &dyn Subprocess,
    tmux: &ScriptedTmux,
    vars: &[(&str, &str)],
    now: f64,
) -> TestResult<Step> {
    let get = |k: &str| {
        vars.iter()
            .find(|(n, _)| *n == k)
            .map(|(_, v)| (*v).to_owned())
    };
    let clock = FakeClock::new(now);
    let deps = LedgerDeps {
        root,
        env: &get,
        environ: &[],
        clock: &clock,
        alive: &live_pid,
        home: None,
        datg: Vec::new(),
        archive: Vec::new(),
    };
    let dash = DashDeps {
        env: &get,
        cwd: root.to_path_buf(),
        clock: Arc::new(FakeClock::new(now)),
    };
    let mut fp = RustFleetPoll::new(deps)
        .with_dashboard(dash)
        .with_tmux(tmux)
        .with_factory_live(FactoryLive::new(runner, cfg));
    let mut state = Json::Obj(Vec::new());
    let ran = run_steps(&mut fp, now, &mut state, None, &["factory_overdue"])?;
    let alerts = ran
        .alerts
        .iter()
        .map(|a| {
            (
                a.s("kind").to_owned(),
                a.s("fingerprint").to_owned(),
                a.s("detail").to_owned(),
            )
        })
        .collect();
    Ok(Step {
        alerts,
        log: fp.take_written(),
        failed: !ran.failures.is_empty(),
    })
}

/// [`step_with`] over the root's own config and an empty environment.
pub fn step(
    root: &Path,
    runner: &dyn Subprocess,
    tmux: &ScriptedTmux,
    now: f64,
) -> TestResult<Step> {
    step_with(root, &config_at(root, &[])?, runner, tmux, &[], now)
}

/// `<root>/<rel>` as JSON.
pub fn json_at(root: &Path, rel: &str) -> TestResult<Value> {
    Ok(serde_json::from_str(&fs::read_to_string(root.join(rel))?)?)
}
