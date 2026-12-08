//! `task_progress.py [--dry-run] [--no-sync] [--task TASK] [--override-pm]`,
//! the `trusty-architect-tasks task-progress` verb (freeze 2b2096bf06, `main`
//! and `start_sync`, lines 232-265).
//!
//! Why: the poller runs the pass every minute, the post-commit worker after a
//! commit and ilio with `--task`; each must get the script's lines, exit code
//! and dashboard sync (#12294 C1b).
//! What: [`run`] parses argv as `main`'s argparse parser does, pulses the
//! trial ledger (`shadow/il`, re-seeded from the live `state.json` on every
//! run) through [`progress_run::run`], prints [`progress_run::report`], then
//! asks [`Deps::sync`] to start `il_dashboard_sync` as `main` does:
//! `--only ID` after a `--task` run (also when the run failed), `--pm-sweep`
//! after a full run that moved a task; never for `--dry-run`, `--no-sync`, a
//! skipped run or a failed full run. A failed run prints
//! `task_progress: <error>` and exits 0, but for an unreadable `tasks.db`:
//! one `task_progress: tasks.db unreadable: <cause>` line, exit 1, no stdout
//! and no sync, `--task` included (#12294, stated deviation).
//! Test: `progress_cli_goldens_replay_through_the_cli`,
//! `progress_cli_fails_closed_on_an_unreadable_db` (tests/tasks_track_progress_cli.rs),
//! `cli_task_progress_prints_the_script_lines` (tests/tasks_track_cli.rs).
// #12294: C1b, the CLI arm moved out of cli.rs with the script's own flags.

use std::path::Path;

use super::cli::{Deps, seed_ledger};
use super::progress_run::{self, Inputs, ProgressRunError, RunArgs};
use super::shadow::ShadowRoot;
use crate::argparse::{self, HELP, Opt, Parsed};
use crate::writers::{Outcome, outcome};

const PROG: &str = "task_progress.py";

const fn opt(long: &'static str, value: bool) -> Opt {
    Opt {
        long,
        short: None,
        value,
    }
}

/// `main`'s parser, in `add_argument` order.
const OPTS: [Opt; 5] = [
    HELP,
    opt("--dry-run", false),
    opt("--no-sync", false),
    opt("--task", true),
    opt("--override-pm", false),
];

const USAGE: &str = "usage: task_progress.py [-h] [--dry-run] [--no-sync] [--task TASK]\n                        [--override-pm]\n";
const HELP_TEXT: &str = "\ntask_progress.py: deterministic task progress from a task's own recorded\nevents and its done-when points (ar-T79, rewritten ar-Ta5@1122).\n\noptions:\n  -h, --help     show this help message and exit\n  --dry-run      print every live task's old -> new figure and a summary;\n                 write nothing\n  --no-sync      do not start il_dashboard_sync after a change\n  --task TASK    compute this one task (no cursor) and start the sync for it\n                 alone\n  --override-pm  also move a task whose dashboard figure came from a newer PM\n                 event\n";

/// Why: the `task-progress` verb, the script's `main`.
/// What: see the module doc. Exit 2 with argparse's usage error for an
/// unknown flag (`--since` included) or a `--task` with no value.
/// Test: `progress_cli_goldens_replay_through_the_cli`,
/// `cli_task_progress_prints_the_script_lines`, `cli_usage_errors_exit_2`.
pub(crate) fn run(
    args: &[String],
    checkout: &Path,
    shadow: &ShadowRoot,
    deps: &mut Deps<'_>,
) -> Outcome {
    let a = match argparse::parse(args, &OPTS, false) {
        Parsed::Run(a) => a,
        Parsed::Help => return outcome(format!("{USAGE}{HELP_TEXT}"), String::new(), 0),
        Parsed::Error(msg) => {
            return outcome(String::new(), argparse::error(USAGE, PROG, &msg), 2);
        }
    };
    let (dry, no_sync) = (a.flags[1], a.flags[2]);
    let task = a.values[3].clone();
    let run_args = RunArgs {
        dry,
        only: task.clone(),
        override_pm: a.flags[4],
    };
    let res = pass(checkout, shadow, deps, &run_args);
    let res = match res {
        Ok(res) => res,
        // #12294: stated deviation, an unreadable tasks.db fails closed: exit 1, no sync.
        Err(Fail::Unreadable(e)) => {
            return outcome(String::new(), format!("task_progress: {e}\n"), 1);
        }
        Err(Fail::Other(e)) => {
            // The script never breaks the poller or a commit: exit 0.
            if let (Some(t), false, false) = (task.as_deref(), dry, no_sync) {
                (deps.sync)(&["--only".to_owned(), t.to_owned()]);
            }
            return outcome(String::new(), format!("task_progress: {e}\n"), 0);
        }
    };
    if res.skipped {
        return outcome(String::new(), String::new(), 0);
    }
    let stdout = progress_run::report(&res, dry);
    if !dry && !no_sync && (!res.results.is_empty() || task.is_some()) {
        let sync_args: Vec<String> = match task {
            Some(t) => vec!["--only".to_owned(), t],
            None => vec!["--pm-sweep".to_owned()],
        };
        (deps.sync)(&sync_args);
    }
    outcome(stdout, String::new(), 0)
}

/// Why a pass failed: an unreadable `tasks.db` (fails closed) or any other
/// error (the script's `task_progress: <error>`, exit 0).
enum Fail {
    Unreadable(String),
    Other(String),
}

/// Seeds the trial ledger from the live one and runs one pass over it.
fn pass(
    checkout: &Path,
    shadow: &ShadowRoot,
    deps: &Deps<'_>,
    args: &RunArgs,
) -> Result<progress_run::RunResult, Fail> {
    let env = |k: &str| (deps.env)(k);
    let live = crate::il::resolve(&crate::il::Where {
        project: checkout.join("local").join("il"),
        session: None,
        state_dir: env("DATG_STATE_DIR").map(Into::into),
        env_session: env("DATG_SESSION"),
        tmux_pane: env("TMUX_PANE"),
    })
    .map_err(|e| Fail::Other(format!("DatgError: {e}")))?;
    seed_ledger(shadow, &live.state).map_err(Fail::Other)?;
    // #12294: the points rule reads tasks.db events and the dashboard root.
    let inputs = Inputs {
        tasks_db: checkout.join("local").join("cache").join("tasks.db"),
        dashboard_root: env("DASHBOARD_ROOT")
            .filter(|r| !r.is_empty())
            .map_or_else(|| checkout.join("local").join("owner-queue"), Into::into),
    };
    let session = env("DATG_SESSION").unwrap_or_default();
    progress_run::run(shadow, &inputs, args, deps.clock, &session).map_err(|e| match e {
        ProgressRunError::TasksDbUnreadable(_) => Fail::Unreadable(e.to_string()),
        _ => Fail::Other(e.to_string()),
    })
}

/// Why: `start_sync(args)`: after a pass, the dashboard picks up the moved
/// figures without waiting for the poller's next sync (#12294 C1b).
/// What: starts `<python> -I <checkout>/scripts/il_dashboard_sync.py <args>`
/// detached (its own process group, stdin/stdout/stderr on `/dev/null`) and
/// does not wait, as the script's `Popen(start_new_session=True)`; a spawn
/// failure is ignored, as its `except OSError: pass`.
/// Test: the arguments are pinned by `progress_cli_goldens_replay_through_the_cli`
/// through [`Deps::sync`]; no test starts a real sync.
pub fn start_sync(checkout: &Path, python: &str, args: &[String]) {
    use std::os::unix::process::CommandExt as _;
    use std::process::{Command, Stdio};
    let script = checkout.join("scripts").join("il_dashboard_sync.py");
    let _ = Command::new(python)
        .arg("-I")
        .arg(script)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn();
}
