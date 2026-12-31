//! `tm fleet init|status` — set up and inspect the Architect (#8436, P2 and P4).
//!
//! Why: the Architect is the one fleet supervisor per user. Its session runs
//! the supervisor profile only when three things agree (#8453): the user-level
//! `[supervisor] projects` allowlist, the project's `profile = "supervisor"`,
//! and the launch stamp. Setting that up by hand meant editing the operator's
//! config file; `tm fleet init` does it in one idempotent command.
//! What: [`init_full`] creates the project (local git repo, no
//! remote), writes the profile request and the allowlist entry — each an
//! atomic write that keeps the rest of the file — seeds the fleet files
//! ([`seed`]), and starts the Architect's tmux session and its poller
//! ([`poller`]); [`run`] then registers a bound Architect with the daemon
//! ([`register`], #8942). [`status()`] reads the four session facts back and exits 1
//! when any is missing. The session is
//! `tm-architect` unless `--session` chose and recorded another name
//! ([`session_name`], #8878 R1). [`relaunch`] restarts the running
//! Architect's `claude` and binds it (#9092). Twin mode (#8878) is out of
//! scope (ruling Q7). [`project`] edits the watch list (#10895), which
//! `init` seeds when it is absent ([`init_full`], #11012).
//! Test: `commands::fleet::tests`, `commands::fleet::preflight::tests`,
//! `commands::fleet::relaunch::tests`, `tests/tm_fleet.rs`.

// #8878 PR2a: `tm fleet bind`. #13682: `pub(crate)` for `tm presence local`.
pub(crate) mod bind;
mod config;
mod dashboard_agent;
// #10033: relaunch refuses inside a Claude Code session.
mod il_init;
mod inside_claude;
// #8902: the pm-guard's Architect pane floor names the launch session.
pub(crate) mod launch;
// #11368: the bundle deploy every `up` and `restart` runs, and its undo copy.
pub(crate) mod launch_backup;
pub(crate) mod launch_deploy;
// #10885: the Architect's Notification hook step and status row.
mod notify_hook;
mod poller;
mod preflight;
// #10895: `tm fleet project add|remove|list` over `local/watch.json`.
mod project;
// #10861: init creates `local/quiet-sessions.txt`.
mod quiet_list;
// #8942: daemon registration and the ruling-2 sidecar prune.
mod register;
// #9092: restart the Architect's `claude` in its session and bind it.
mod relaunch;
pub(crate) mod restart; // #11365
mod seed;
// #10161 D3c: the Architect agents, under the skills' deploy rule.
mod seed_agents;
// #11773: the read-only drift report and `up --strict`'s classifier.
pub(crate) mod seed_drift;
mod session_name;
// #12308: the launch shim's failed record write, relayed to init/relaunch.
pub(crate) mod shim_record;
pub(crate) mod up; // #11364
// #8939: `tm env` checks the same binding `tm fleet status` reports.
pub(crate) mod status;

use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use trusty_mpm::core::content_source::Fetch;
use trusty_mpm::core::project_config::PROJECT_CONFIG_FILE;
use trusty_mpm::core::project_skill_tier::architect_seed::{ArchitectSeed, ArchitectSeedError};
use trusty_mpm::session_manager::architect_register::collector_session_name;

use self::config::Edit;
use self::session_name::SessionNames;
use crate::cli::FleetAction;

pub(crate) use self::launch::ARCHITECT_SESSION;
// #11058: `tm doctor` names a kept core script lacking this release's wiring.
pub(crate) use self::seed::wiring::{
    CHECK as SEED_WIRING_CHECK, doctor_row as seed_wiring_doctor_row,
};
pub(crate) use self::status::status;
// #11364: what `tm architect up|attach|restart` reuse.
pub(crate) use self::register::register as register_architect;
// #12839: a plain `tm` brings a stopped Architect record up through relaunch.
pub(crate) use self::relaunch::{ArchitectFuture, resume_architect};
pub(crate) use self::session_name::recorded_names;
// #11821 P6b: `tm paths set` refuses a hooked session with the same markers.
pub(crate) use self::inside_claude::refuse_command_inside_claude_code;

/// Whether this process runs inside a Claude Code session (#10033 markers).
pub(crate) fn inside_claude_code() -> bool {
    !inside_claude::present_markers(|name| std::env::var_os(name)).is_empty()
}

/// Dispatch `tm fleet <action>` against the process home.
///
/// Why: the CLI entry point; every function below takes `home` so a test
/// never touches the operator's `~/.trusty-mpm`.
/// What: resolves the home and the directory, runs [`init_full`],
/// [`status()`] or [`relaunch::relaunch`], and prints the report. `init` and
/// `relaunch` return an error, so exit 1, when a step failed; `status` does
/// when the setup is incomplete.
/// Test: `tests/tm_fleet.rs`.
pub(crate) async fn run(action: FleetAction) -> anyhow::Result<()> {
    let home = dirs::home_dir().context("cannot resolve the home directory")?;
    match action {
        FleetAction::Init {
            dir,
            no_launch,
            session,
            dashboard_takeover,
        } => {
            // #8878 R1: a bad name refuses before anything is read or written.
            let session = session.as_deref().map(SessionNames::new).transpose()?;
            let dir = resolve_dir(dir.as_deref(), &home)?;
            // #11012: the registry and tmux sessions the watch-list seed reads.
            let watch = project::init_watch().await;
            let seed = |dir: &Path| ArchitectSeed::resolve_for(dir, Fetch::OnFirstUse);
            let names = session.as_ref();
            let mut report = init_full(&dir, &home, !no_launch, TMUX, names, seed, Some(&watch))?;
            // #10571 P1b: the dashboard's login start, once the scripts are seeded.
            if !report.failed() {
                let shipped = seed::embedded_contents(dashboard_agent::SCRIPT).unwrap_or_default();
                report.steps.extend(dashboard_agent::login_steps(
                    &dir,
                    &home,
                    !no_launch,
                    dashboard_takeover,
                    shipped,
                ));
            }
            // #8942: after the poller step, so its pane can be placed.
            if let Some(reg) = report.registration.take() {
                report.steps.push(register::register(&reg).await);
            }
            print!("{}", report.render());
            // See G0b auto-setup: reports its own failures; #11587: only a
            // failed trusty-browser sign fails init. #13504: `--no-launch`
            // runs no `cargo install`. #14847: it never registers trusty-browser.
            use crate::commands::auto_setup::{CargoInstall, run_and_print};
            let signing = run_and_print(CargoInstall::for_fleet_init(!no_launch), false);
            init_verdict(&report, signing)
        }
        FleetAction::Status { dir, json, session } => {
            let session = session.as_deref().map(SessionNames::new).transpose()?;
            let dir = resolve_dir(dir.as_deref(), &home)?;
            let mut report = status(&dir, &home, TMUX, session.as_ref());
            // #8878 PR-I: name why this session is not the bound Architect.
            report.this_session = Some(status::this_session_check(
                &report.dir,
                // #8938: the status walk reaches the `claude` above the Bash shell.
                status::this_session_env(),
                trusty_mpm::core::config::MpmConfig::load_default,
            ));
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print!("{}", report.render());
            }
            if !report.complete {
                bail!("the Architect is not fully set up in {}", dir.display());
            }
            Ok(())
        }
        // #12839: one path, shared with a plain `tm` that meets the stopped Architect.
        FleetAction::Relaunch {
            dir,
            session,
            after_server_loss,
        } => {
            // #14511: the daemon's run starts an absent Architect or nothing.
            let ops = if after_server_loss {
                relaunch::AFTER_LOSS
            } else {
                relaunch::LIVE
            };
            relaunch::relaunch_printed(&home, dir.as_deref(), session.as_deref(), ops).await
        }
        // #8878 PR2a: re-bind a running Architect after presence.
        FleetAction::Bind => {
            let root = home.join(crate::commands::pm_guard_trust_anchor::ANCHOR_ROOT);
            let env = crate::commands::pm_guard_trust_anchor::HookEnv {
                home: Some(home.clone()),
                ..status::this_session_env()
            };
            let source = trusty_mpm::core::presence_key::KeySource::ambient(&root);
            let auth = trusty_mpm::core::presence_local::LocalAuthenticator;
            let config = trusty_mpm::core::config::MpmConfig::load_default;
            println!(
                "{}",
                bind::bind(&env, config, &auth, &source, &root, bind::live_pane)?
            );
            Ok(())
        }
        FleetAction::Project { action } => project::run(action, &home).await,
    }
}

/// The Architect directory: `--dir` made absolute, else the one Architect
/// `home`'s config records, else
/// [`DEFAULT_ARCHITECT_DIR`](trusty_mpm::core::architect_store::DEFAULT_ARCHITECT_DIR)
/// under `home` (#10944 Q5: the pick is the lib's, shared with the daemon).
///
/// Why: #8995 — a bare `tm fleet status` checked the default while the
/// operator's Architect was recorded elsewhere.
/// What: without `--dir`, the recorded Architects are [`config::architects`]
/// of `home`'s `~/.trusty-mpm/config.toml`. One is returned as recorded; none
/// gives the default. A config that is absent, unreadable or malformed counts
/// as none: `status` reports such a file in its `allowlist` row and `init`
/// refuses it. More than one is an error asking for `--dir`.
/// Test: `dir_overrides_the_default`,
/// `status_without_dir_checks_the_recorded_architect`,
/// `two_recorded_architects_ask_for_dir`.
pub(crate) fn resolve_dir(dir: Option<&str>, home: &Path) -> anyhow::Result<PathBuf> {
    if let Some(dir) = dir {
        return std::path::absolute(dir).with_context(|| format!("invalid --dir {dir:?}"));
    }
    // #8995: the recorded Architect wins over the default.
    let path = user_config_path(home);
    let recorded = read_or_empty(&path)
        .and_then(|raw| config::parse_user_config(&raw, &path))
        .map(|(_, typed)| config::architects(&typed))
        .unwrap_or_default();
    // #10944 Q5: the pick is the lib's, so the daemon resolves the same directory.
    match trusty_mpm::core::architect_store::pick_architect_dir(&recorded, home) {
        Ok(dir) => Ok(dir),
        Err(many) => bail!(
            "{} records more than one Architect in `[supervisor] projects` ({}); pass --dir",
            path.display(),
            many.iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// How `init` and `status` read tmux (#8436 P4 fix).
///
/// Why: the unit tests must never reach a real tmux server, where a running
/// `tm-architect` made every fixture fail with "already runs".
/// What: production passes [`TMUX`]; every unit test passes a stub.
/// Test: `a_live_architect_on_the_test_server_does_not_reach_a_fixture`.
#[derive(Clone, Copy)]
pub(crate) struct Probe {
    /// Session `name` and its first pane; see [`launch::pane_state`].
    pub(crate) pane: fn(&str) -> launch::PaneState,
    /// The launch stamp on session `name`; see [`launch::launch_stamp`].
    pub(crate) stamp: fn(&str) -> Option<String>,
    /// The `claude` PID in session `name`; see [`launch::claude_pid`].
    pub(crate) claude: fn(&str) -> Option<u32>,
}

/// The real tmux server.
pub(crate) const TMUX: Probe = Probe {
    pane: launch::pane_state,
    stamp: launch::launch_stamp,
    claude: launch::claude_pid,
};

/// What one `init` step did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Step {
    /// The step wrote something.
    Changed(String),
    /// The step found its work already done.
    Unchanged(String),
    /// The step did not run.
    Skipped(String),
    /// The step ran and failed; `init` reports it and the command exits 1.
    Failed(String),
}

impl Step {
    /// The step's report line; shared by `init` and `relaunch` (#9092).
    pub(crate) fn render_line(&self) -> String {
        let (mark, text) = match self {
            Self::Changed(t) => ("done     ", t),
            Self::Unchanged(t) => ("unchanged", t),
            Self::Skipped(t) => ("skipped  ", t),
            Self::Failed(t) => ("FAILED   ", t),
        };
        format!("  {mark}  {text}\n")
    }
}

/// The steps one `init` run took, in order.
#[derive(Debug, Default)]
pub(crate) struct InitReport {
    /// One entry per step.
    pub(crate) steps: Vec<Step>,
    /// This run started the Architect but found no `claude` to bind (#8878
    /// ruling A), or found its session running unbound (#8878 R1); a warning,
    /// never a failure. #10448: a record that does not land fails instead.
    pub(crate) unbound: bool,
    /// The daemon registration to send, set only when the Architect's
    /// session runs bound (#8942); [`run`] sends it.
    pub(crate) registration: Option<trusty_mpm::session_manager::ArchitectRegistration>,
}

/// The closing verdict of `tm fleet init`: failed steps first, then signing.
///
/// Why (#12447): `tctl install` (#12443) reads the browser-sign error text as
/// "only the browser is unsigned"; that holds only while a failed step is
/// reported ahead of the sign failure.
/// What: the error names the first FAILED step ([`failed_verdict`], #13045).
/// Test: `a_failed_init_step_is_reported_before_a_browser_sign_failure`,
/// `the_verdict_names_the_first_failed_step_13045`.
pub(crate) fn init_verdict(report: &InitReport, signing: anyhow::Result<()>) -> anyhow::Result<()> {
    failed_verdict("init", &report.steps)?;
    signing.context("tm fleet init failed")
}

/// `Err` naming the first FAILED step of `tm fleet <command>`, else `Ok`.
///
/// Why: #13045 — the report goes to stdout and an installer shows only the
/// last stderr line, so a bare "see the FAILED step above" hid the cause.
/// What: `tm fleet <command> failed: <first FAILED text>; see the FAILED step above`.
/// Test: `the_verdict_names_the_first_failed_step_13045`.
pub(crate) fn failed_verdict(command: &str, steps: &[Step]) -> anyhow::Result<()> {
    match steps.iter().find_map(|s| match s {
        Step::Failed(text) => Some(text),
        _ => None,
    }) {
        Some(text) => bail!("tm fleet {command} failed: {text}; see the FAILED step above"),
        None => Ok(()),
    }
}

impl InitReport {
    /// Whether any step wrote anything.
    pub(crate) fn changed(&self) -> bool {
        self.steps.iter().any(|s| matches!(s, Step::Changed(_)))
    }

    /// Whether any step failed.
    pub(crate) fn failed(&self) -> bool {
        self.steps.iter().any(|s| matches!(s, Step::Failed(_)))
    }

    /// One line per step, then a summary line.
    pub(crate) fn render(&self) -> String {
        let mut out: String = self.steps.iter().map(Step::render_line).collect();
        out.push_str(if self.failed() {
            "The Architect is not fully set up: fix the FAILED step and run `tm fleet init` again.\n"
        } else if self.unbound {
            // #8436 P4 fix: an unbound Architect is set up, but not fully.
            "Architect set up (NOT bound: anchor writes will be denied; see the warning above). \
             Check it with `tm fleet status`.\n"
        } else if self.changed() {
            "Architect set up. Check it with `tm fleet status`.\n"
        } else {
            "Nothing changed: the Architect is already set up.\n"
        });
        out
    }
}

/// Set up the Architect project in `dir`; see the module doc.
///
/// Why: acceptance 1-3 of #8436, under the P2 brief: idempotent, atomic, and
/// fail-closed on a file it cannot parse.
/// What: first refuses a directory fleet init must never own (see
/// [`preflight::check`]) and continues with its canonical path. Reads and
/// parses both config files BEFORE writing anything, then refuses when
/// another Architect exists (an allow-listed supervisor project
/// elsewhere, or `tm-architect` running in another directory). Then, in
/// order: create `dir`; `git init` when `dir/.git` is absent (no remote is
/// ever added); request the profile; add the allowlist entry; write the
/// fleet files ([`seed::deploy`], P4); start the session when `launch` and it
/// is not already running; start the poller ([`poller::step`], P4). A poller
/// that cannot start is a [`Step::Failed`], never a warning.
/// Test: `a_second_run_changes_nothing`,
/// `a_malformed_config_fails_and_is_left_byte_identical`,
/// `an_unrelated_key_and_comment_survive_the_allowlist_write`,
/// `a_second_architect_elsewhere_is_refused`,
/// `the_home_directory_is_refused_however_it_is_spelled`,
/// `a_first_run_seeds_the_architect_project`,
/// `fleet_init_fails_closed_when_the_poller_does_not_start`.
#[cfg(test)]
pub(crate) fn init(
    dir: &Path,
    home: &Path,
    launch: bool,
    probe: Probe,
) -> anyhow::Result<InitReport> {
    init_with_session(dir, home, launch, probe, None)
}

/// `init`, with the `--session` choice (#8878 R1); production runs
/// [`init_full`] (#11012).
///
/// Why: see [`session_name`]; the default run must stay what `init` was.
/// What: the names are `session`, else the recorded `[supervisor] session`,
/// else `tm-architect`; a recorded value that does not parse or validate
/// refuses before any write. A `session` that differs from the recorded names
/// refuses while either recorded session exists or tmux cannot say
/// ([`refuse_rename`]), and is otherwise recorded after the allowlist write.
/// Every later step (the one-Architect check, the launch, the stamp, the
/// launch record, the poller) uses the chosen names.
/// Test: `init_with_a_session_records_it_and_status_reads_it_back`,
/// `a_rename_is_refused_while_the_recorded_session_runs`,
/// `a_malformed_recorded_name_refuses_init_and_fails_status`,
/// `the_default_session_writes_no_key`.
#[cfg(test)]
pub(crate) fn init_with_session(
    dir: &Path,
    home: &Path,
    launch: bool,
    probe: Probe,
    session: Option<&SessionNames>,
) -> anyhow::Result<InitReport> {
    // #9132: like a launch, a first run fetches the content release once.
    init_with_seed(dir, home, launch, probe, session, |dir| {
        ArchitectSeed::resolve_for(dir, Fetch::OnFirstUse)
    })
}

/// [`init_with_session`] with the seed loader named.
///
/// Why: #9132 — the template and skills are read from content, and a missing
/// seed file must refuse the run before it writes anything.
/// What: runs `load_seed` on the checked path right after the config reads,
/// before the first write; its error ends the run.
/// Test: `a_seed_that_does_not_resolve_writes_nothing`.
#[cfg(test)]
pub(crate) fn init_with_seed(
    dir: &Path,
    home: &Path,
    launch: bool,
    probe: Probe,
    session: Option<&SessionNames>,
    load_seed: impl FnOnce(&Path) -> Result<ArchitectSeed, ArchitectSeedError>,
) -> anyhow::Result<InitReport> {
    init_full(dir, home, launch, probe, session, load_seed, None)
}

/// The `init` steps with the seed loader named, also seeding the watch list (#11012).
///
/// Why: issue #11012 — installing the Architect creates `local/watch.json`.
/// What: after the fleet files and before the launch, so the Architect's
/// first pass reads the seeded list, runs [`project::init_steps`]; `None`
/// skips that step. Its FAILED line makes `init` exit 1.
/// Test: `init_full_seeds_the_list_before_the_launch_step_and_a_rerun_keeps_it`.
pub(crate) fn init_full(
    dir: &Path,
    home: &Path,
    launch: bool,
    probe: Probe,
    session: Option<&SessionNames>,
    load_seed: impl FnOnce(&Path) -> Result<ArchitectSeed, ArchitectSeedError>,
    watch: Option<&project::InitWatch>,
) -> anyhow::Result<InitReport> {
    // #8436: the preflight runs before any read or write, and every later step
    // uses the path it checked (code-critic BLOCK: `--dir $HOME` was accepted).
    let checked = preflight::check(dir, home)?;
    let dir = checked.as_path();
    let config_path = user_config_path(home);
    let config_raw = read_or_empty(&config_path)?;
    let (config_doc, user_config) = config::parse_user_config(&config_raw, &config_path)?;
    let project_path = dir.join(PROJECT_CONFIG_FILE);
    let project_raw = read_or_empty(&project_path)?;
    config::request_architect_profile(&project_raw, &project_path)?;
    // #8878 R1: the recorded names, then the chosen ones, before any write.
    let current = match session_name::recorded(&config_doc, &config_path)? {
        Some(name) => SessionNames::new(&name)?,
        None => SessionNames::default_names(),
    };
    let names = session.cloned().unwrap_or_else(|| current.clone());
    if names != current {
        refuse_rename(&current, &names, probe)?;
    }
    refuse_second_architect(&user_config, dir, probe, &names)?;
    // #9132: fail closed before the first write. #12878: only a seed the
    // Architect cannot run without refuses; a missing skill or agent warns.
    let seed = load_seed(dir).context("tm fleet init writes nothing without its seed files")?;

    let mut report = InitReport::default();
    report.steps.push(if dir.is_dir() {
        Step::Unchanged(format!("project directory {}", dir.display()))
    } else {
        std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
        Step::Changed(format!("created project directory {}", dir.display()))
    });
    report.steps.push(git_init(dir)?);

    let edit = config::request_architect_profile(&project_raw, &project_path)?;
    report.steps.push(write_edit(
        &project_path,
        edit,
        "`profile = \"supervisor\"` in",
    )?);
    // #3981: the allowlist is the operator's grant, kept outside every
    // project's write boundary. #8436 ruling Q6 departs from that: `tm fleet
    // init` always writes it, also when a PM session runs the command.
    let edit = config::add_allowlist_entry(&config_raw, dir, &config_path)?;
    // #8878 R1: the session key is edited over the allowlist edit's text.
    let session_edit = match (session, &edit) {
        (None, _) => None,
        (Some(_), Edit::Changed(text)) => {
            Some(session_name::record_name(text, &names, &config_path)?)
        }
        (Some(_), Edit::Unchanged) => Some(session_name::record_name(
            &config_raw,
            &names,
            &config_path,
        )?),
    };
    let label = format!("`[supervisor] projects` entry {} in", dir.display());
    report.steps.push(write_edit(&config_path, edit, &label)?);
    if let Some(edit) = session_edit {
        let label = format!("`[supervisor] session = \"{}\"` in", names.architect());
        report.steps.push(write_edit(&config_path, edit, &label)?);
    }
    // #10885: after the config edits; fails `init` only on its config write.
    report.steps.push(notify_hook::step(dir, home, None));

    // #8436 P4: the seeded CLAUDE.md must exist before the launch, whose
    // instruction pipeline creates a stub CLAUDE.md when none is there.
    report.steps.extend(seed::deploy(dir, &seed)?);
    report.steps.extend(seed::warning_steps(&seed)); // #12878
    // #10161 D3c: the Architect agents, under the skills' deploy rule.
    report.steps.extend(seed_agents::steps(dir, home, &seed));
    // #11012: the watch list, seeded once from live sessions; never replaced.
    if let Some(watch) = watch {
        // #11012 review: the dashboard collector is the Architect's too.
        let collector = collector_session_name(names.architect());
        let own = [names.architect(), names.poll(), collector.as_str()];
        report.steps.extend(project::init_steps(dir, watch, &own));
    }
    // #10571/#10579: the Architect's own Intent Ledger and its hooks, on install and upgrade.
    // #10459: never before a launch's Claude Code version refusal; the launch step reports it.
    let version_ok = !launch
        || trusty_mpm::core::architect_claude_version::require_architect_claude_version().is_ok();
    if version_ok && !dir.join(status::STALE_RECORDS_DIR).is_dir() {
        report.steps.extend(il_init::steps(dir, names.architect()));
    }
    // #8942 ruling 2: before the launch writes this run's sidecar.
    report.steps.extend(register::prune_step(home, probe));
    let (step, unbound) = launch_step(dir, home, launch, probe, &names)?;
    // #8942: a running, bound Architect is registered; a skipped launch is not.
    if !unbound && !matches!(step, Step::Skipped(_)) {
        report.registration = Some(register::registration(dir, &names));
    }
    report.steps.push(step);
    report.unbound = unbound;
    // #10357: no poller beside an Architect that is not bound.
    report.steps.push(if unbound {
        poller::unbound(&names)
    } else {
        poller::step(dir, launch, probe, &names)
    });
    Ok(report)
}

/// `~/.trusty-mpm/config.toml` under `home`.
pub(crate) fn user_config_path(home: &Path) -> PathBuf {
    trusty_mpm::core::architect_store::user_config_path(home)
}

/// A file's text, or `""` when it does not exist.
fn read_or_empty(path: &Path) -> anyhow::Result<String> {
    match std::fs::read_to_string(path) {
        Ok(raw) => Ok(raw),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(err) => Err(err).with_context(|| format!("cannot read {}", path.display())),
    }
}

/// Refuse to rename the Architect's sessions while the recorded ones exist.
///
/// Why: #8878 R1 — a new name would start a second Architect (or poller)
/// beside the one still running under the recorded name.
/// What: fails when `current`'s Architect or poller session exists (live or
/// dead pane) or tmux cannot be read for it, naming the command that stops it.
/// Test: `a_rename_is_refused_while_the_recorded_session_runs`,
/// `a_rename_is_refused_while_only_the_recorded_poller_runs`.
fn refuse_rename(
    current: &SessionNames,
    wanted: &SessionNames,
    probe: Probe,
) -> anyhow::Result<()> {
    for session in [current.architect(), current.poll()] {
        match (probe.pane)(session) {
            launch::PaneState::Absent => {}
            launch::PaneState::Unknown(err) => bail!(
                "cannot rename the Architect session to {}: tmux session {session} cannot be \
                 read ({err})",
                wanted.architect()
            ),
            launch::PaneState::Live(_) | launch::PaneState::Dead(_) => bail!(
                "cannot rename the Architect session to {}: the recorded session {session} \
                 still exists; stop it with `tmux kill-session -t ={session}` first, or run \
                 without --session",
                wanted.architect()
            ),
        }
    }
    Ok(())
}

/// Refuse when an Architect other than `dir` already exists.
fn refuse_second_architect(
    user_config: &trusty_mpm::core::config::MpmConfig,
    dir: &Path,
    probe: Probe,
    names: &SessionNames,
) -> anyhow::Result<()> {
    if let Some(other) = config::other_architects(user_config, dir).first() {
        bail!(
            "an Architect is already set up at {}; there is one per user. Run `tm fleet status \
             --dir {}`, or remove that entry from `[supervisor] projects` first",
            other.display(),
            other.display()
        );
    }
    let wanted = std::fs::canonicalize(dir).ok();
    let session = names.architect();
    match (probe.pane)(session).dir() {
        Some(running) if Some(&running) != wanted.as_ref() => bail!(
            "tmux session {session} already runs in {}; there is one Architect per user",
            running.display()
        ),
        _ => Ok(()),
    }
}

/// `git init` in `dir` unless it already holds a repository. Adds no remote.
fn git_init(dir: &Path) -> anyhow::Result<Step> {
    if dir.join(".git").exists() {
        return Ok(Step::Unchanged(
            "git repository (no remote added)".to_owned(),
        ));
    }
    let out = preflight::git()
        .args(["init", "--quiet"])
        .arg(dir)
        .output()
        .context("failed to run `git init`")?;
    if !out.status.success() {
        bail!(
            "`git init` failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(Step::Changed(
        "initialised a local git repository with no remote".to_owned(),
    ))
}

/// Write `edit` to `path` atomically, or report it unchanged.
fn write_edit(path: &Path, edit: Edit, label: &str) -> anyhow::Result<Step> {
    let what = format!("{label} {}", path.display());
    match edit {
        Edit::Unchanged => Ok(Step::Unchanged(what)),
        Edit::Changed(text) => {
            trusty_common::atomic_file::write_atomic(path, text.as_bytes())
                .with_context(|| format!("cannot write {}", path.display()))?;
            Ok(Step::Changed(format!("wrote {what}")))
        }
    }
}

/// Start the session unless told not to or already running; the flag is
/// whether the Architect is unbound (see [`InitReport::unbound`]).
///
/// Why: #8878 R1 critic MEDIUM — a session already running under the chosen
/// name may hold a `claude` tm never launched, and `init` must not call that
/// set up.
/// What: a running session is checked with [`status::bound`]; not bound is a
/// warning and the unbound flag. Otherwise starts and records the Architect;
/// #10448: a launch record that does not land is `Err` ([`launch::start`]).
/// Test: `a_running_unbound_session_is_reported_by_init`,
/// `fleet_init_fails_and_stops_the_architect_when_its_record_cannot_be_written`.
fn launch_step(
    dir: &Path,
    home: &Path,
    launch: bool,
    probe: Probe,
    names: &SessionNames,
) -> anyhow::Result<(Step, bool)> {
    let session = names.architect();
    if (probe.pane)(session).dir().is_some() {
        return Ok(match status::bound(dir, home, probe, session) {
            Ok(_) => (
                Step::Unchanged(format!(
                    "tmux session {session} is running, bound as the Architect"
                )),
                false,
            ),
            Err(why) => {
                let text = format!(
                    "tmux session {session} is running but is not a bound Architect ({why}); \
                     exit claude and kill the session, then re-run `tm fleet init`"
                );
                eprintln!("warning: {text}");
                (Step::Unchanged(text), true)
            }
        });
    }
    if !launch {
        return Ok((
            Step::Skipped(format!(
                "session start (--no-launch); start it with `tm fleet init --dir {}`",
                dir.display()
            )),
            false,
        ));
    }
    // #8878 ruling A: the record binds the Architect identity to this claude.
    let (binding, conversation) = launch::start(dir, home, session)?;
    // #8981: a set-aside conversation is said on stderr and in the summary.
    use trusty_mpm::core::architect_conversation::ConversationStart;
    if let ConversationStart::Fresh {
        reason: Some(_), ..
    } = &conversation
    {
        eprintln!("warning: {}", conversation.describe());
    }
    let (bound, unbound) = match binding {
        Ok(record) => (format!("bound to claude pid {}", record.pid), false),
        // #10448: only `Unbound::NoClaude` gets here; a record that did not
        // land already failed `launch::start`.
        Err(err) => {
            eprintln!("warning: the Architect process was NOT recorded: {err}");
            let text = format!(
                "NOT bound to its claude ({err}), so it cannot write the trust anchors; stop \
                 the session and re-run `tm fleet init` to bind it"
            );
            (text, true)
        }
    };
    let step = Step::Changed(format!(
        "started tmux session {session} on the `opus` alias, {bound}, {} with remote control \
         on; attach with `tmux attach -t ={session}`",
        conversation.describe()
    ));
    Ok((step, unbound))
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

#[cfg(test)]
#[path = "notify_hook_tests.rs"]
mod notify_hook_tests;

#[cfg(test)]
#[path = "quiet_list_tests.rs"]
mod quiet_list_tests;
