//! `tctl uninstall <member>`: remove an opt-in member that tctl placed (#13842).
//!
//! Why: tctl had no uninstall. Removing trusty-review by hand left it in the
//! install record, so `tctl stack health` read `degraded` and later installs
//! and upgrades failed on the missing binary; the retired launchd units, the
//! MCP entries and any mise shim stayed behind.
//!
//! What: [`run`] parses the member against [`UNINSTALL_ALLOW_LIST`], refuses a
//! run with no terminal and no `--yes`, and hands a [`Host`] built from the
//! process to [`run_with`], which runs the steps in the issue's order: preflight
//! (also under `--dry-run`), evict the retired launchd units, remove the
//! tctl-owned binaries, `mise reshim`, forget the install-record entry, remove
//! the cwd `.mcp.json` key and the tm-wide entry, and a final presence check.
//! Data, logs, credentials, trusty-search and trusty-analyze are kept.
//!
//! Test: `uninstall_tests.rs` (every step through injected seams),
//! `tests/uninstall_review_13842.rs` (the real binary in a sandbox).

mod preflight;
mod report;
mod steps;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::content_step::{CommandRunner, ProcessRunner};
use super::service_bootstrap::{RealServiceEnv, ServiceEnv};
use preflight::Preflight;
use report::{Report, Step, StepStatus};
#[cfg(test)]
use {preflight::HitClass, report::Status};

/// The members `tctl uninstall` accepts (#13842).
///
/// Why: only an opt-in member may be uninstalled, or a bare `tctl upgrade`
/// would reinstall it. `uninstall_tests::allow_list_is_a_subset_of_opt_in_members_13842`
/// pins this list inside `stable_set::OPT_IN_MEMBERS`.
pub(crate) const UNINSTALL_ALLOW_LIST: &[&str] = &["trusty-review"];

/// Removed, or already absent.
pub(crate) const EXIT_OK: i32 = 0;
/// A step failed; the run stopped there.
pub(crate) const EXIT_FAILED: i32 = 2;
/// Usage error, no confirmation, or a declined prompt; nothing changed.
pub(crate) const EXIT_USAGE: i32 = 3;

/// How long one helper command (`cargo`, `mise`, `tm`, `git`, `ps`) may run.
const HELPER_DEADLINE: Duration = Duration::from_secs(120);

/// What one uninstall run was asked to do.
#[derive(Clone, Debug)]
pub(crate) struct Options {
    /// The allow-listed member.
    pub(crate) member: String,
    /// List every step and change nothing.
    pub(crate) dry_run: bool,
}

/// Everything the steps read from or change on the host, behind seams.
///
/// Why: the failure paths must be unit-testable without the real HOME, PATH,
/// launchd domain or `~/.cargo`; [`ServiceEnv`] is the launchd seam, and
/// [`CommandRunner`] runs `cargo`, `mise`, `tm`, `git` and `ps`.
/// What: production values come from [`Host::from_process`]; tests point every
/// path at a temp root.
pub(crate) struct Host<'a> {
    /// The home directory (`~/.local/bin`, `~/.trusty-review`).
    pub(crate) home: PathBuf,
    /// `$CARGO_HOME/bin`, tctl's install directory.
    pub(crate) install_dir: Option<PathBuf>,
    /// The `PATH` every lookup searches.
    pub(crate) path_var: Option<OsString>,
    /// The current directory, whose `.mcp.json` loses the member's key.
    pub(crate) cwd: PathBuf,
    /// The install record.
    pub(crate) record_path: Result<PathBuf, String>,
    /// The member's data directory, kept.
    pub(crate) data_dir: Option<PathBuf>,
    /// The kept webhook inbox, when the member has one.
    pub(crate) inbox_root: Option<PathBuf>,
    /// Directories holding mise shims.
    pub(crate) mise_shim_dirs: Vec<PathBuf>,
    /// launchd.
    pub(crate) service: &'a dyn ServiceEnv,
    /// Helper commands.
    pub(crate) runner: &'a dyn CommandRunner,
}

impl<'a> Host<'a> {
    /// The host as this process sees it.
    ///
    /// What: home from `dirs`, `$CARGO_HOME/bin` from the shared resolver,
    /// `PATH` and cwd from the environment, and every data path resolved
    /// without creating it, so a dry run changes nothing.
    pub(crate) fn from_process(
        member: &str,
        service: &'a dyn ServiceEnv,
        runner: &'a dyn CommandRunner,
    ) -> Result<Self, String> {
        use trusty_common::data_dir::resolve_data_dir_no_create;
        use trusty_common::webhook_relay::{inbox_app_name, INBOX_DIR_NAME, REVIEW_SOURCE};

        let home = dirs::home_dir().ok_or("could not resolve the home directory")?;
        let cwd = std::env::current_dir()
            .map_err(|e| format!("could not read the current directory: {e}"))?;
        let data_dir = resolve_data_dir_no_create(member).ok();
        let inbox_root = (inbox_app_name(REVIEW_SOURCE) == Some(member))
            .then(|| data_dir.as_ref().map(|d| d.join(INBOX_DIR_NAME)))
            .flatten();
        let mise_shim_dirs = mise_shim_dirs(
            &home,
            std::env::var_os("MISE_DATA_DIR"),
            std::env::var_os("XDG_DATA_HOME"),
        );
        Ok(Self {
            home,
            install_dir: crate::download::default_install_dir(),
            path_var: std::env::var_os("PATH"),
            cwd,
            record_path: super::deployment_record::record_path_no_create(),
            data_dir,
            inbox_root,
            mise_shim_dirs,
            service,
            runner,
        })
    }
}

impl Host<'_> {
    /// Every `name` on [`Host::path_var`], first hit first.
    pub(crate) fn which_all(&self, name: &str) -> Vec<PathBuf> {
        which::which_in_all(name, self.path_var.as_ref(), &self.cwd)
            .map(Iterator::collect)
            .unwrap_or_default()
    }

    /// The first `name` on [`Host::path_var`].
    pub(crate) fn which(&self, name: &str) -> Option<PathBuf> {
        self.which_all(name).into_iter().next()
    }

    /// `~/.local/bin`, where pre-#5777 installs placed binaries.
    pub(crate) fn legacy_bin_dir(&self) -> PathBuf {
        self.home.join(".local").join("bin")
    }

    /// `$CARGO_HOME`, the parent of [`Host::install_dir`].
    pub(crate) fn cargo_home(&self) -> Option<&Path> {
        self.install_dir.as_deref()?.parent()
    }
}

/// Where mise keeps its shims: `$MISE_DATA_DIR/shims`, else
/// `$XDG_DATA_HOME/mise/shims`, plus `~/.local/share/mise/shims`.
///
/// Test: `mise_shim_dirs_follow_the_mise_env_13842`.
pub(crate) fn mise_shim_dirs(
    home: &Path,
    mise_data_dir: Option<OsString>,
    xdg_data_home: Option<OsString>,
) -> Vec<PathBuf> {
    let nonempty = |v: Option<OsString>| v.filter(|s| !s.is_empty()).map(PathBuf::from);
    let mut dirs = Vec::new();
    if let Some(dir) = nonempty(mise_data_dir) {
        dirs.push(dir.join("shims"));
    } else if let Some(xdg) = nonempty(xdg_data_home) {
        dirs.push(xdg.join("mise").join("shims"));
    }
    let default = home.join(".local").join("share").join("mise").join("shims");
    if !dirs.contains(&default) {
        dirs.push(default);
    }
    dirs
}

/// Picks the one allow-listed member out of the positional arguments.
///
/// What: `Err` (a usage error, exit 3) for no member, more than one, or a name
/// not on [`UNINSTALL_ALLOW_LIST`].
/// Test: `parse_member_refuses_bare_extra_and_other_members_13842`.
pub(crate) fn parse_member(members: &[String]) -> Result<String, String> {
    let allowed = UNINSTALL_ALLOW_LIST.join(", ");
    match members {
        [] => Err(format!(
            "name the member to uninstall; `tctl uninstall` accepts: {allowed}"
        )),
        [one] if UNINSTALL_ALLOW_LIST.contains(&one.as_str()) => Ok(one.clone()),
        [one] => Err(format!(
            "`tctl uninstall` does not remove {one}; it accepts only: {allowed}"
        )),
        _ => Err(format!(
            "`tctl uninstall` takes one member, got {}: {}",
            members.len(),
            members.join(", ")
        )),
    }
}

/// What the confirmation gate decided.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Gate {
    /// Run: `--yes`, or a dry run that changes nothing.
    Proceed,
    /// Ask on the terminal first.
    Prompt,
    /// No terminal and no `--yes`: exit 3 (DOC-5 §3.3).
    Refuse,
}

/// The confirmation gate, pure so the non-TTY refusal is testable.
///
/// Test: `gate_refuses_without_a_terminal_or_yes_13842`.
pub(crate) fn gate(dry_run: bool, yes: bool, is_tty: bool) -> Gate {
    match (dry_run || yes, is_tty) {
        (true, _) => Gate::Proceed,
        (false, true) => Gate::Prompt,
        (false, false) => Gate::Refuse,
    }
}

/// A clap usage error on `uninstall`: exit 3, nothing run (#13842 review).
///
/// What: prints clap's message as a usage error (one JSON object with `json`).
/// Test: `tests/uninstall_review_13842.rs::uninstall_usage_errors_exit_3_and_other_subcommands_keep_2_13842`.
pub fn usage_error(message: &str, json: bool) -> i32 {
    Report::usage(None, false, message.trim_end().to_owned()).emit(json)
}

/// `tctl uninstall <member> [--dry-run] [-y] [--json]`.
///
/// Why: the one supported way to take trusty-review off a host so that no
/// tctl health check, install or upgrade trips over what is left.
/// What: refuses with exit 3 for a bare run, any member off the allow-list, or
/// a run with no terminal and no `--yes`; prompts on a terminal without
/// `--yes` (a "no" exits 3). Otherwise runs [`run_with`] against the real host
/// and prints one human report, or with `--json` one object. Exit codes: 0
/// removed or already absent, 2 a step failed, 3 usage.
/// Test: `tests/uninstall_review_13842.rs` (exit codes, JSON shape, dry run,
/// full run); `uninstall_tests.rs` covers the steps behind it.
pub fn run(members: &[String], dry_run: bool, yes: bool, json: bool) -> i32 {
    let member = match parse_member(members) {
        Ok(member) => member,
        Err(why) => return Report::usage(members.first().cloned(), dry_run, why).emit(json),
    };
    let usage = |why: &str| Report::usage(Some(member.clone()), dry_run, why.to_owned());
    match gate(dry_run, yes, super::progress_ui::is_tty()) {
        Gate::Proceed => {}
        Gate::Refuse => {
            return usage("no terminal to confirm on; rerun with `--yes` (or `--dry-run`)")
                .emit(json);
        }
        Gate::Prompt => {
            let question = format!(
                "Uninstall {member}? Its data, logs and credentials are kept, and so are \
                 trusty-search and trusty-analyze."
            );
            if !super::progress_ui::prompt_yes_no(&question) {
                return usage("declined at the prompt; nothing changed").emit(json);
            }
        }
    }
    let runner = ProcessRunner::with_deadline(HELPER_DEADLINE);
    let host = match Host::from_process(&member, &RealServiceEnv, &runner) {
        Ok(host) => host,
        Err(why) => return Report::failed_early(member, dry_run, why).emit(json),
    };
    run_with(&host, &Options { member, dry_run }).emit(json)
}

/// The uninstall steps against `host`, in the issue's order (#13842).
///
/// What: preflight first; a preflight failure (a foreign copy, a corrupt
/// record, a recorded path that is not the member's file) stops the run before
/// any change. A dry run then plans each step and stops. Otherwise each step
/// runs in order and the first failure stops the run with exit 2. The notes
/// (kept data, processes, webhook inbox, leftovers, reinstall steps) are read
/// last, whatever the outcome.
/// Test: `uninstall_tests.rs`.
pub(crate) fn run_with(host: &Host<'_>, opts: &Options) -> Report {
    let member = opts.member.as_str();
    let mut report = Report::new(member, opts.dry_run);
    match preflight::run(host, member) {
        Err(why) => {
            report.push(Step::failed(steps::PREFLIGHT, why));
        }
        Ok(pre) => {
            report.path_hits.clone_from(&pre.hits);
            report.push(pre.step());
            if opts.dry_run {
                for step in steps::plan(host, &pre, member) {
                    report.push(step);
                }
            } else {
                run_steps(host, &pre, member, &mut report);
            }
        }
    }
    report.notes = Some(report::notes(host, member));
    report.finish()
}

/// Runs the changing steps until one fails.
fn run_steps(host: &Host<'_>, pre: &Preflight, member: &str, report: &mut Report) {
    let sequence: [&dyn Fn() -> Step; 7] = [
        &|| steps::evict(host, member),
        &|| steps::remove_binaries(host, pre, member),
        &|| steps::mise_reshim(host, pre, member),
        &|| steps::forget_record(host, member),
        &|| steps::mcp_project(host, member),
        &|| steps::mcp_tm(host, member),
        &|| steps::final_check(host, member),
    ];
    for step in sequence {
        let step = step();
        let failed = step.status == StepStatus::Failed;
        report.push(step);
        if failed {
            return;
        }
    }
}

#[cfg(test)]
#[path = "../uninstall_tests.rs"]
mod tests;
