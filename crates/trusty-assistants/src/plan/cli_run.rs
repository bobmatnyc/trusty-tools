//! `ta plan tick|run|install-agent` (#12836).
//!
//! Why: kept apart from `cli` so that file stays under the size cap.
//! What: `tick` ticks every home once and prints each run (with `--json`
//! one object `{"runs": [...], "errors": [...]}`); `run` installs the
//! SIGTERM/SIGINT handlers, prints one readiness line on stderr and runs
//! [`super::run::run_loop`] on a store watch (#13293) until a signal, then
//! exits 0; `install-agent` writes the launchd plist under `$HOME` (or prints
//! it with `--dry-run`).
//! Test: `tests/plan_cli.rs` — `tick_with_nothing_due_posts_nothing`,
//! `plan_run_exits_zero_on_sigterm`,
//! `install_agent_writes_the_plist_under_home_only`.

use anyhow::{Context, Result};
use chrono::Utc;
use tokio::signal::unix::{SignalKind, signal};

use super::PlanError;
use super::agent::{
    AgentSpec, Unit, ask_agent_data_dirs, ask_agent_roots, choose_data_dir, choose_root,
    install_prepared, prepare_unit, resolve_ta,
};
use super::check_live::LiveChecks;
use super::check_tick::tick_all;
use super::cli::{Flags, no_positional, root};
use super::load::{
    LoadStamp, LoadTarget, SystemLaunchctl, changed_since_load, current_uid, dry_run_lines,
    load_recorded, stamp_path,
};
use super::run::{SAFETY_CHECK, run_loop};
use super::tick::{DaemonPoster, TickReport, homes_under};
use super::watch::{NotifyWatch, StoreEvents};
use crate::assistants::{ASSISTANTS_DIR_ENV, LEGACY_ASSISTANTS_DIR_ENV};

/// Print a tick's runs on stdout and its store errors on stderr.
fn print_report(report: &TickReport) {
    for run in &report.runs {
        println!("{}", run.line());
    }
    for error in &report.errors {
        eprintln!("plan store: {error}");
    }
    // #12797: the finished-handoff turns.
    for line in &report.handoffs {
        println!("{line}");
    }
    for error in &report.handoff_errors {
        eprintln!("handoff notify: {error}");
    }
}

/// `ta plan tick`. A store that cannot be used is exit 1 after the others ran.
pub(crate) async fn tick(flags: &Flags, json: bool) -> Result<()> {
    no_positional(flags)?;
    let homes = homes_under(&root()?)?;
    let poster = DaemonPoster::current_exe()?;
    let checks = LiveChecks::current_exe()?;
    let report = tick_all(&homes, &poster, &checks, Utc::now()).await;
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
    let checks = LiveChecks::current_exe()?;
    let mut term = signal(SignalKind::terminate())?;
    let mut int = signal(SignalKind::interrupt())?;
    let shutdown = async move {
        tokio::select! {
            _ = term.recv() => {}
            _ = int.recv() => {}
        }
    };
    // #13293 (Du6): the runner wakes on a plan-store change or a due plan;
    // its one timer is the ten-minute safety check.
    eprintln!(
        "{} plan run: watching {}; wakes when a plan store changes or a plan is due, \
         and re-reads the stores every {}s as a safety check",
        crate::cli::BIN_NAME,
        root.display(),
        SAFETY_CHECK.as_secs()
    );
    let watch = NotifyWatch::new(&root);
    run_loop(
        &root,
        &poster,
        Some(&checks),
        StoreEvents::new(),
        watch,
        shutdown,
        print_report,
    )
    .await;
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

/// `ta plan install-agent [--dry-run] [--load]` and (#12951) `ta runner
/// install-agent [--dry-run] [--load]`: write (or print) `unit`'s launchd
/// plist. #13141: `--load` then loads it through [`load_recorded`] (bootstrap
/// when not loaded, nothing when the load stamp matches this plist and `ta`,
/// bootout and bootstrap when either differs or `--restart` is given); with
/// `--dry-run` it prints those steps on stderr and runs no launchctl.
/// #13389: the existing plist is read before anything is written or loaded;
/// the variables kept from it are printed by name only.
/// Test: `install_agent_writes_the_plist_under_home_only` (`tests/plan_runner.rs`),
/// `kept_names_are_printed_and_values_are_not` (`tests/plan_runner.rs`),
/// `a_kept_credential_is_warned_about_by_name` (`tests/plan_runner.rs`),
/// `runner_install_agent_keeps_added_variables` (`tests/runner.rs`),
/// `runner_install_agent_writes_only_its_plist` (`tests/runner.rs`),
/// `install_agent_load_dry_run_prints_the_steps_and_runs_nothing`
/// (`tests/plan_runner.rs`), `super::tests::load_tests`.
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
    // #12797: the tm socket the installer names reaches the runner too.
    let tm_socket = std::env::var_os(trusty_common::mpm_rpc::TRUSTY_MPM_SOCKET_ENV)
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from);
    let spec = AgentSpec {
        ta,
        assistants_root: agreed_root(&home)?,
        home,
        data_dir,
        tm_socket,
    };
    let load = flags.has("--load");
    let restart = flags.has("--restart");
    if restart && !load {
        return Err(PlanError::Usage("--restart needs --load".to_string()).into());
    }
    // #13141: "changed" is against the stamp of the last successful load
    // (plist body and `ta` binary), never the plist on disk, which this run
    // writes before it loads.
    // #13389: an existing plist that cannot be carried over stops here.
    let prepared = prepare_unit(&spec, unit)?;
    // #8236: names only, on stderr, in a dry run too.
    for warning in prepared.credential_warnings() {
        eprintln!("{warning}");
    }
    let current = LoadStamp::of(prepared.body(), &spec.ta)
        .with_context(|| format!("read {}", spec.ta.display()))?;
    let stamp = stamp_path(&spec.home, &unit.label());
    let target = LoadTarget {
        uid: current_uid(),
        label: unit.label(),
        changed: changed_since_load(&stamp, &current),
        plist: spec.plist_path_of(unit),
        restart,
    };
    if flags.has("--dry-run") {
        eprintln!("data dir: {shown}");
        if load {
            for line in dry_run_lines(&target) {
                eprintln!("{line}");
            }
        }
        if let Some(line) = prepared.kept_line() {
            eprintln!("{line}");
        }
        print!("{}", prepared.printable(&spec, unit));
        return Ok(());
    }
    let path = install_prepared(&spec, unit, &prepared)?;
    println!("data dir: {shown}");
    println!("wrote {}", path.display());
    if let Some(line) = prepared.kept_line() {
        println!("{line}");
    }
    if !load {
        println!(
            "not loaded; to start it: launchctl bootstrap gui/$(id -u) {} (or re-run with --load)",
            path.display()
        );
        return Ok(());
    }
    // #13141: the stamp is written only after the load succeeded.
    let steps = load_recorded(&SystemLaunchctl, &target, &stamp, &current)?;
    if steps.is_empty() {
        println!("already loaded from this plist and ta; nothing to do");
    }
    for step in &steps {
        println!("ran {}", step.command_line());
    }
    Ok(())
}
