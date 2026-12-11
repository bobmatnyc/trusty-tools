//! `ta plan tick|run|install-agent` (#12836).
//!
//! Why: kept apart from `cli` so that file stays under the size cap.
//! What: `tick` ticks every home once and prints each run (with `--json`
//! one object `{"runs": [...], "errors": [...]}`); `run` installs the
//! SIGTERM/SIGINT handlers, prints one readiness line on stderr and runs
//! [`super::run::run_loop`] until a signal, then exits 0; `install-agent`
//! writes the launchd plist under `$HOME` (or prints it with `--dry-run`).
//! Test: `tests/plan_cli.rs` — `tick_with_nothing_due_posts_nothing`,
//! `plan_run_exits_zero_on_sigterm`,
//! `install_agent_writes_the_plist_under_home_only`.

use anyhow::Result;
use chrono::Utc;
use tokio::signal::unix::{SignalKind, signal};

use super::PlanError;
use super::agent::{
    AgentSpec, Unit, ask_agent_data_dirs, ask_agent_roots, choose_data_dir, choose_root,
    install_unit, render_unit_plist, resolve_ta,
};
use super::cli::{Flags, no_positional, root};
use super::run::{RESCAN, run_loop};
use super::tick::{DaemonPoster, TickReport, homes_under, tick_homes};
use crate::assistants::{ASSISTANTS_DIR_ENV, LEGACY_ASSISTANTS_DIR_ENV};

/// Print a tick's runs on stdout and its store errors on stderr.
fn print_report(report: &TickReport) {
    for run in &report.runs {
        println!("{}", run.line());
    }
    for error in &report.errors {
        eprintln!("plan store: {error}");
    }
}

/// `ta plan tick`. A store that cannot be used is exit 1 after the others ran.
pub(crate) async fn tick(flags: &Flags, json: bool) -> Result<()> {
    no_positional(flags)?;
    let homes = homes_under(&root()?)?;
    let poster = DaemonPoster::current_exe()?;
    let report = tick_homes(&homes, &poster, Utc::now()).await;
    if json {
        println!("{}", serde_json::json!(report));
    } else {
        print_report(&report);
    }
    if !report.errors.is_empty() {
        let failed = format!("{} plan store(s) could not be used", report.errors.len());
        return Err(PlanError::Homes(failed).into());
    }
    Ok(())
}

/// `ta plan run`: tick until SIGTERM or SIGINT, then exit 0.
pub(crate) async fn run(flags: &Flags) -> Result<()> {
    no_positional(flags)?;
    let root = root()?;
    let poster = DaemonPoster::current_exe()?;
    let mut term = signal(SignalKind::terminate())?;
    let mut int = signal(SignalKind::interrupt())?;
    let shutdown = async move {
        tokio::select! {
            _ = term.recv() => {}
            _ = int.recv() => {}
        }
    };
    eprintln!(
        "{} plan run: watching {}; re-reads the plan stores at least every {}s",
        crate::cli::BIN_NAME,
        root.display(),
        RESCAN.as_secs()
    );
    run_loop(&root, &poster, RESCAN, shutdown, print_report).await;
    eprintln!("{} plan run: stopped", crate::cli::BIN_NAME);
    Ok(())
}

/// The root the runner's plist sets: the live ask agents' `TA_ASSISTANTS_DIR`
/// when they set one, else this process's root. An explicit root in this
/// process's environment that differs from theirs is refused.
/// Test: `install_agent_takes_the_live_ask_agents_root` (`tests/plan_runner.rs`).
fn agreed_root(home: &std::path::Path) -> Result<std::path::PathBuf> {
    // #13141: the runner must read the plan stores the ask daemons use.
    let live = ask_agent_roots(home)
        .map_err(|e| PlanError::Homes(format!("read the ask agent plists: {e}")))?;
    let explicit = [ASSISTANTS_DIR_ENV, LEGACY_ASSISTANTS_DIR_ENV]
        .iter()
        .any(|key| std::env::var_os(key).is_some_and(|v| !v.is_empty()));
    let env = if explicit { Some(root()?) } else { None };
    match choose_root(env, &live).map_err(PlanError::DataDir)? {
        Some(theirs) => Ok(theirs),
        None => Ok(root()?),
    }
}

/// `ta plan install-agent [--dry-run]` and (#12951) `ta runner
/// install-agent [--dry-run]`: write (or print) `unit`'s launchd plist.
/// Test: `install_agent_writes_the_plist_under_home_only` (`tests/plan_cli.rs`),
/// `runner_install_agent_writes_only_its_plist` (`tests/runner.rs`).
pub(crate) fn install_agent_unit(flags: &Flags, unit: Unit) -> Result<()> {
    no_positional(flags)?;
    let ta = resolve_ta(std::env::var_os("PATH").as_deref()).ok_or_else(|| {
        PlanError::Usage(
            "no `ta` on PATH (looked beside trusty-console first); put the installed ta on PATH"
                .to_string(),
        )
    })?;
    let home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(std::path::PathBuf::from)
        .ok_or_else(|| PlanError::Homes("HOME is not set".to_string()))?;
    // #12836 critic fix 3: the data dir is explicit and must match the
    // live ask agents', so the runner reaches their sockets.
    let live = ask_agent_data_dirs(&home)
        .map_err(|e| PlanError::Homes(format!("read the ask agent plists: {e}")))?;
    let env = std::env::var_os("TRUSTY_DATA_DIR_OVERRIDE")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from);
    let flag = flags.one("--data-dir").map(std::path::Path::new);
    let data_dir = choose_data_dir(flag, env, &live).map_err(PlanError::DataDir)?;
    let shown = data_dir.as_ref().map_or_else(
        || "the platform default (TRUSTY_DATA_DIR_OVERRIDE unset)".to_string(),
        |d| d.display().to_string(),
    );
    let spec = AgentSpec {
        ta,
        assistants_root: agreed_root(&home)?,
        home,
        data_dir,
    };
    if flags.has("--dry-run") {
        eprintln!("data dir: {shown}");
        print!("{}", render_unit_plist(&spec, unit));
        return Ok(());
    }
    let path = install_unit(&spec, unit)?;
    println!("data dir: {shown}");
    println!("wrote {}", path.display());
    println!(
        "not loaded; to start it: launchctl bootstrap gui/$(id -u) {}",
        path.display()
    );
    Ok(())
}
