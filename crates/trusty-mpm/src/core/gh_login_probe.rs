//! Where the daemon asks `gh` whether an account is logged in (#9091).
//!
//! Why: the daemon runs under launchd, which passes no `GH_CONFIG_DIR`. An
//! operator whose shell exports one (a per-context dir such as
//! `~/.config/gh-<org>`) may have no `~/.config/gh` at all, so the daemon's
//! own `gh auth status` answers "You are not logged into any GitHub hosts"
//! while the operator's `gh` lists every account. The `--account` clone path
//! never hit this: it runs `gh` in tm's per-account dir
//! (`<state_root>/gh-accounts/<login>`, from
//! [`crate::core::gh_account_dir::tm_account_dir`]).
//!
//! What: [`probe_gh_login`] asks `gh auth status` in the daemon's own
//! environment and, with `GH_CONFIG_DIR` set, in each dir
//! [`AccountDirSources::candidates`] names for the login: the project's
//! pinned config dir and tm's per-account dir, which is the dir the clone path
//! uses. A dir that does not exist is not asked; one whose `config.yml`
//! would make gh migrate it is refused before gh runs there (#8510). The
//! answers are merged by [`merge_probes`]. [`classify_auth_status`] turns one
//! run into a [`GhAuthProbe`] and keeps "could not run gh" apart from "gh
//! reports no logged-in account".
//!
//! Test: `gh_login_probe_tests.rs`.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use trusty_common::gh::{GhCommand, GhOutput};

use crate::core::gh_account::{
    GH_CONFIG_DIR_ENV, GhAccountStatus, GhAuthProbe, parse_gh_account_status_from_auth_status,
};
use crate::core::gh_account_dir::{AccountDirSources, refuse_unmigrated_config};

/// Runs `gh auth status`, with `GH_CONFIG_DIR` set to the dir when one is given.
///
/// `Err` carries why `gh` could not be spawned. The seam lets tests stand in a
/// fake `gh` per config dir with no `PATH` change and no subprocess.
pub(crate) type AuthStatusRunner =
    Arc<dyn Fn(Option<&Path>) -> Result<GhOutput, String> + Send + Sync>;

/// gh's own words for a host with no account at all.
const NO_HOSTS: &str = "not logged into any GitHub hosts";

/// gh's own words for an account whose stored token it rejected.
const FAILED_LOGIN: &str = "Failed to log in to";

/// Classify one `gh auth status` run (#9091).
///
/// Why: "gh could not be run" and "gh ran and reports no account" are
/// different facts, and only the second is the caller's to fix. A non-zero
/// exit carrying neither an account line nor gh's own "not logged in" words
/// (a broken config, a crash) is neither fact, so it is not a "none".
/// What: a spawn failure is `Inconclusive("could not run gh: <reason>")`.
/// Output naming a logged-in account, gh's "not logged into any GitHub hosts",
/// or a rejected-token line is `Answered`. Any other output is `Inconclusive`
/// with the exit status and a fixed category only — never gh's own text, which
/// can name a host, a login or a config path, because the reason reaches the
/// 503 body and the debug log.
/// Test: `a_spawn_failure_is_could_not_run_gh`,
/// `gh_reporting_no_hosts_is_a_definite_none`,
/// `an_unrecognised_failure_is_not_a_none`.
pub(crate) fn classify_auth_status(run: Result<GhOutput, String>) -> GhAuthProbe {
    let out = match run {
        Ok(out) => out,
        Err(why) => return GhAuthProbe::Inconclusive(format!("could not run gh: {why}")),
    };
    let text = out.combined();
    let status = parse_gh_account_status_from_auth_status(&text);
    if !status.logged_in.is_empty() || text.contains(NO_HOSTS) || text.contains(FAILED_LOGIN) {
        return GhAuthProbe::Answered(status);
    }
    let exit = out
        .code
        .map_or_else(|| "a signal".to_string(), |c| format!("exit {c}"));
    // #9091: no gh output in the reason — it reaches the 503 body and the log.
    GhAuthProbe::Inconclusive(format!(
        "could not read gh's answer: `gh auth status` ended with {exit}, and its output \
         named no account and matched no known gh message"
    ))
}

/// The real runner: `gh auth status` through the workspace's one `gh` entry point.
///
/// `gh_path` is [`with_gh_path`]'s test seam; production passes `None`. The
/// child is killed at `timeout`, which ends after [`probe_gh_login_with`]'s
/// deadline, so that deadline still decides the timeout message.
fn run_auth_status(
    dir: Option<&Path>,
    gh_path: Option<&OsStr>,
    timeout: Duration,
) -> Result<GhOutput, String> {
    let mut cmd = GhCommand::new(["auth", "status"]);
    if let Some(dir) = dir {
        // #9750: a scoped probe runs the real gh, not the calling session's shim.
        cmd = crate::core::gh_shim_path::bypass_session_shim(cmd).env(GH_CONFIG_DIR_ENV, dir);
    }
    // #12964: `output_blocking` on an abandoned thread left a hung gh running.
    gh_output_bounded(&with_gh_path(cmd, gh_path), timeout).unwrap_or_else(|| {
        Err(format!(
            "`gh auth status` did not answer within {timeout:?}"
        ))
    })
}

/// Run `cmd` to completion, or kill it at `timeout` (#12964).
///
/// Why: the thread-based `gh_account::run_bounded` stops waiting at its bound
/// but leaves the thread blocked in `Command::output()`, and nothing kills the
/// `gh` child. A hung `gh` (a network stall, a credential prompt) stayed
/// running, one more per call.
/// What: runs `cmd` through `bounded_proc::run_bounded`, which spawns it in its
/// own process group and SIGKILLs and reaps that group at `timeout`. `None` is
/// a timeout. `Some(Err)` keeps `GhCommand::output_blocking`'s wording for a
/// spawn failure; any other runner failure names the command and the failure.
/// stdin is null, as `Command::output()` gave it, so `gh` can never prompt.
/// Test: `a_hung_gh_login_probe_is_killed_at_its_bound`,
/// `a_hung_scoped_gh_auth_status_is_killed_at_its_bound`,
/// `the_scoped_status_reports_a_missing_gh`.
pub(crate) fn gh_output_bounded(
    cmd: &GhCommand,
    timeout: Duration,
) -> Option<Result<GhOutput, String>> {
    use crate::core::bounded_proc::{BoundedError, run_bounded};
    use trusty_common::gh::GhError;
    let mut std_cmd = cmd.to_std_command();
    std_cmd.stdin(std::process::Stdio::null());
    Some(match run_bounded(std_cmd, timeout) {
        Ok(out) => Ok(GhOutput::from_parts(
            cmd.argv_display(),
            out.status.code(),
            out.stdout,
            out.stderr,
        )),
        Err(BoundedError::TimedOut) => return None,
        Err(BoundedError::Spawn(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            Err(GhError::NotInstalled.to_string())
        }
        Err(BoundedError::Spawn(source)) => Err(GhError::Spawn {
            args: cmd.argv_display(),
            source,
        }
        .to_string()),
        Err(other) => Err(format!("`gh {}` {other}", cmd.argv_display())),
    })
}

/// [`gh_output_bounded`], requiring a zero exit and non-blank stdout (#12964).
///
/// What: the bounded form of `GhCommand::nonempty_stdout_blocking`, with the
/// same error wording: a non-zero exit is `GhError::NonZero`'s text and blank
/// stdout is `GhError::Empty`'s. `None` is a timeout; `Ok` is stdout, trimmed.
/// Test: `the_api_probe_reads_an_answering_gh`,
/// `the_token_call_reads_an_answering_gh`, `the_token_call_reports_a_missing_gh`,
/// `the_bounded_stdout_call_fails_on_a_non_zero_exit`,
/// `the_bounded_stdout_call_fails_on_blank_stdout`.
pub(crate) fn gh_nonempty_stdout_bounded(
    cmd: &GhCommand,
    timeout: Duration,
) -> Option<Result<String, String>> {
    let run = gh_output_bounded(cmd, timeout)?;
    Some(run.and_then(|out| {
        let out = out.ok().map_err(|e| e.to_string())?;
        let trimmed = out.stdout_trimmed().to_string();
        if trimmed.is_empty() {
            return Err(trusty_common::gh::GhError::Empty { args: out.args }.to_string());
        }
        Ok(trimmed)
    }))
}

/// Give `cmd` the `PATH` `gh_path` names, or leave it as built (#12964).
///
/// Why: a test seam. The hang tests run a stub `gh` as a real child through
/// each probe's own body; naming the child's `PATH` finds the stub without
/// changing this process's environment.
/// What: `Some(path)` sets the child's `PATH` last, so it wins over any `PATH`
/// the command already set; `None` returns `cmd` unchanged, which is what every
/// production caller passes.
/// Test: `a_hung_gh_login_probe_is_killed_at_its_bound`.
pub(crate) fn with_gh_path(cmd: GhCommand, gh_path: Option<&OsStr>) -> GhCommand {
    match gh_path {
        Some(path) => cmd.env("PATH", path),
        None => cmd,
    }
}

/// Run one `gh auth status` as `cmd` and kill it if it outlives `timeout`
/// (#12943).
///
/// Why: `gh_account::run_bounded` stops waiting at its bound but abandons the
/// thread, and that thread stays blocked in `Command::output()` with the `gh`
/// child still running. Each doctor run against a hung `gh` left one more child
/// behind.
/// What: runs `cmd` through `bounded_proc::run_bounded`, which spawns it in its
/// own process group and SIGKILLs and reaps that group at `timeout`, then
/// classifies the run with [`classify_auth_status`]. A timeout is
/// `Inconclusive` with the reason the abandoned-thread probe gave; a spawn
/// failure keeps `GhCommand::output_blocking`'s wording.
/// Test: `a_hung_gh_auth_status_is_killed_at_the_row_bound`.
pub(crate) fn probe_gh_auth_command(cmd: &GhCommand, timeout: Duration) -> GhAuthProbe {
    use crate::core::bounded_proc::{BoundedError, run_bounded};
    use trusty_common::gh::GhError;
    // #12943: kill the child at the bound; an abandoned thread does not.
    let run = match run_bounded(cmd.to_std_command(), timeout) {
        Ok(out) => Ok(GhOutput::from_parts(
            cmd.argv_display(),
            out.status.code(),
            out.stdout,
            out.stderr,
        )),
        Err(BoundedError::TimedOut) => {
            return GhAuthProbe::Inconclusive(format!(
                "`gh auth status` did not answer within {timeout:?}"
            ));
        }
        Err(BoundedError::Spawn(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            Err(GhError::NotInstalled.to_string())
        }
        Err(BoundedError::Spawn(source)) => Err(GhError::Spawn {
            args: cmd.argv_display(),
            source,
        }
        .to_string()),
        Err(other) => Err(format!("`gh {}` {other}", cmd.argv_display())),
    };
    classify_auth_status(run)
}

/// Ask `gh` whether `login` is logged in, in every place tm keeps gh state for it.
///
/// Why: see the module docs — the daemon's own environment can hold no gh
/// config while the operator's accounts live in a pinned dir or in tm's
/// per-account dir.
/// What: one `gh auth status` in the daemon's environment, plus one per
/// existing candidate dir from `sources` with `GH_CONFIG_DIR` set. A candidate
/// that cannot be named safely, or that [`refuse_unmigrated_config`] refuses,
/// is `Inconclusive` and gh never runs there. All runs start together and
/// share one `timeout`; a run still going at the deadline, or ending after it,
/// is `Inconclusive`. A run still going is then given [`KILL_GRACE`] to finish,
/// which is when the real runner has killed its `gh` (#12964). The answers are
/// merged by [`merge_probes`].
/// Test: `a_hung_gh_login_probe_is_killed_at_its_bound`,
/// `a_run_past_the_deadline_is_unknown_not_none`,
/// `a_pinned_config_dir_with_two_accounts_is_seen_under_launchd`,
/// `the_clone_paths_account_dir_is_seen_under_launchd`,
/// `gh_missing_everywhere_fails_closed_with_its_reason`,
/// `a_dir_gh_would_migrate_is_never_asked`.
pub(crate) fn probe_gh_login_with(
    login: &str,
    sources: &AccountDirSources,
    timeout: Duration,
    run: AuthStatusRunner,
) -> GhAuthProbe {
    let mut asked: Vec<Option<PathBuf>> = vec![None];
    let mut probes: Vec<GhAuthProbe> = Vec::new();
    for candidate in sources.candidates(login) {
        let dir = match candidate {
            Ok(dir) => dir,
            Err(why) => {
                probes.push(GhAuthProbe::Inconclusive(why));
                continue;
            }
        };
        if !dir.exists() {
            continue;
        }
        match refuse_unmigrated_config(&dir) {
            Ok(()) => asked.push(Some(dir)),
            Err(why) => probes.push(GhAuthProbe::Inconclusive(why)),
        }
    }

    let deadline = Instant::now() + timeout;
    let pending: Vec<(Option<PathBuf>, mpsc::Receiver<Option<GhAuthProbe>>)> = asked
        .into_iter()
        .map(|dir| {
            let (tx, rx) = mpsc::channel();
            let (run, for_thread) = (Arc::clone(&run), dir.clone());
            std::thread::spawn(move || {
                let out = run(for_thread.as_deref());
                // #12964: a run that ended past the deadline is a timeout,
                // whatever it returned — the runner's own kill lands there.
                let _ = tx.send((Instant::now() < deadline).then(|| classify_auth_status(out)));
            });
            (dir, rx)
        })
        .collect();
    let mut late = Vec::new();
    for (dir, rx) in pending {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok(Some(probe)) => probes.push(probe),
            Ok(None) => probes.push(timed_out(dir.as_deref(), timeout)),
            Err(_) => {
                probes.push(timed_out(dir.as_deref(), timeout));
                late.push(rx);
            }
        }
    }
    // #12964: wait, bounded, for each timed-out runner to kill and reap its gh,
    // so no child of this probe outlives the call.
    let grace_end = Instant::now() + KILL_GRACE;
    for rx in late {
        let _ = rx.recv_timeout(grace_end.saturating_duration_since(Instant::now()));
    }
    let merged = merge_probes(login, probes);
    tracing::debug!(login, ?merged, "#9091: gh login probe");
    merged
}

/// How long past its deadline [`probe_gh_login_with`] waits for a timed-out
/// runner to finish killing its `gh` (#12964). The real runner's kill lands a
/// poll interval after the deadline; the wait only bounds a runner that hangs.
const KILL_GRACE: Duration = Duration::from_secs(2);

/// The unknown answer for a `gh auth status` run in `dir` that missed the
/// deadline; `None` is the daemon's own environment.
fn timed_out(dir: Option<&Path>, timeout: Duration) -> GhAuthProbe {
    let place = dir.map_or_else(
        || "the daemon's environment".to_string(),
        |d| d.display().to_string(),
    );
    GhAuthProbe::Inconclusive(format!(
        "`gh auth status` in {place} did not answer within {timeout:?}"
    ))
}

/// Fold several `gh auth status` answers into one for `login`.
///
/// Why: one place that can answer is enough to accept a login, but a "none"
/// is only definite when every place answered.
/// What: the union of every answered `logged_in` (case-insensitive, first
/// spelling kept) and the first answered `active`. `Answered(union)` when the
/// union holds `login` or nothing was inconclusive; otherwise
/// `Inconclusive` with every reason, joined by `; `.
/// Test: `an_answer_elsewhere_outranks_an_unknown`,
/// `gh_missing_everywhere_fails_closed_with_its_reason`.
fn merge_probes(login: &str, probes: Vec<GhAuthProbe>) -> GhAuthProbe {
    let mut status = GhAccountStatus::default();
    let mut unknown: Vec<String> = Vec::new();
    for probe in probes {
        match probe {
            GhAuthProbe::Answered(answer) => {
                for name in answer.logged_in {
                    if !status
                        .logged_in
                        .iter()
                        .any(|known| known.eq_ignore_ascii_case(&name))
                    {
                        status.logged_in.push(name);
                    }
                }
                status.active = status.active.or(answer.active);
            }
            GhAuthProbe::Inconclusive(why) => unknown.push(why),
        }
    }
    if unknown.is_empty() || status.canonical_logged_in_login(login).is_some() {
        GhAuthProbe::Answered(status)
    } else {
        GhAuthProbe::Inconclusive(unknown.join("; "))
    }
}

/// Production entry point for the daemon's `gh_user` check (#9091).
///
/// Why: the daemon must see the accounts the operator's own `gh` sees, which
/// its launchd environment alone does not show it.
/// What: candidates come from [`AccountDirSources::for_origin`] for `origin`
/// (the static config's binding for it), with `pinned_config_dir` (the
/// registry record's own `github.config_dir`) taking that slot when set, and
/// tm's per-account dir under the state root. The daemon's own gh config dir
/// is not a candidate: the environment run already asks it. Blocking; run it
/// off the async executor.
/// Test: `a_hung_gh_login_probe_is_killed_at_its_bound`,
/// `the_login_probe_reads_an_answering_gh`,
/// `the_login_probe_reports_a_missing_gh` through
/// [`probe_gh_login_on_path`]; the decisions are [`probe_gh_login_with`]'s.
pub(crate) fn probe_gh_login(
    login: &str,
    origin: Option<&str>,
    pinned_config_dir: Option<PathBuf>,
    timeout: Duration,
) -> GhAuthProbe {
    probe_gh_login_on_path(login, origin, pinned_config_dir, timeout, None)
}

/// [`probe_gh_login`] with the `gh` children's `PATH` named (#12964 test seam).
///
/// What: [`probe_gh_login`]'s whole body; `gh_path` goes to [`with_gh_path`]
/// for every run, and `None` is the production call.
/// Test: `a_hung_gh_login_probe_is_killed_at_its_bound`.
pub(crate) fn probe_gh_login_on_path(
    login: &str,
    origin: Option<&str>,
    pinned_config_dir: Option<PathBuf>,
    timeout: Duration,
    gh_path: Option<&OsStr>,
) -> GhAuthProbe {
    let state_root = crate::core::paths::FrameworkPaths::default().root;
    let mut sources = match origin {
        Some(origin) => AccountDirSources::for_origin(
            &crate::core::trusty_tools_config::TrustyToolsConfig::load(),
            origin,
            state_root,
            None,
        ),
        None => AccountDirSources {
            state_root: Some(state_root),
            ..AccountDirSources::default()
        },
    };
    if pinned_config_dir.is_some() {
        sources.static_config_dir = pinned_config_dir;
    }
    let gh_path = gh_path.map(OsStr::to_os_string);
    let run: AuthStatusRunner =
        Arc::new(move |dir: Option<&Path>| run_auth_status(dir, gh_path.as_deref(), timeout));
    probe_gh_login_with(login, &sources, timeout, run)
}

#[cfg(test)]
#[path = "gh_login_probe_tests.rs"]
mod tests;
