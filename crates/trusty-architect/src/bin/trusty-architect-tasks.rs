//! `trusty-architect-tasks <verb> [...]`: the Rust port of the task-tracking
//! scripts' command lines (#12292 W3d1): `task-progress` (`task_progress.py`),
//! `task-tokens` (`task_tokens.py`), `track-gh` (`track_gh.py`) and
//! `task-ingest` (`task_ingest.py`), the W3d2 verbs, and (#12471 W3d3)
//! `task-steer`, `task-reconcile`, `goal-reconcile` and `work-driver`, and
//! (#12299 W4b slice 5) `dashboard-feed` and `board-feed`.
//!
//! Why: one binary for the tracking jobs, so the poller cutover swaps one path.
//! What: finds the Architect checkout at or above the working directory and
//! runs `trusty_architect::tasks::track::cli::run` on the system clock with
//! this process's environment and stdin. Every verb writes only under
//! `<checkout>/local/cache/shadow/` until the poller flip; it is wired into
//! no poller, hook or schedule. `task-progress` starts the checkout's
//! `scripts/il_dashboard_sync.py` as the script does (#12294 C1b).
//! Test: `the_binary_refuses_outside_a_checkout`, `cli_writes_only_under_the_shadow_dir`.

use std::io::Write;
use std::process::ExitCode;

use trusty_architect::SystemClock;
use trusty_architect::tasks::track::cli::{Deps, run, start_sync};
use trusty_architect::writers::find_checkout;

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let cwd = std::env::current_dir().ok();
    let checkout = cwd.as_deref().and_then(find_checkout);
    let env = |k: &str| std::env::var(k).ok();
    let mut stdin = std::io::stdin();
    // #12294: C1b, `task_progress.start_sync`; the interpreter as the poller's (`ARCHITECT_PYTHON`).
    let python = env("ARCHITECT_PYTHON")
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| "python3".to_owned());
    let mut sync = |args: &[String]| {
        if let Some(co) = checkout.as_deref() {
            start_sync(co, &python, args);
        }
    };
    let mut deps = Deps {
        clock: &SystemClock,
        env: &env,
        checkout: checkout.as_deref(),
        home: std::env::var_os("HOME").map(Into::into),
        exe: std::env::current_exe().ok(),
        stdin: &mut stdin,
        sync: &mut sync,
    };
    let out = run(&argv, &mut deps);
    // A closed pipe on the reader's side is not this program's failure.
    let _ = std::io::stdout().write_all(out.stdout.as_bytes());
    let _ = std::io::stderr().write_all(out.stderr.as_bytes());
    ExitCode::from(u8::try_from(out.code).unwrap_or(2))
}
