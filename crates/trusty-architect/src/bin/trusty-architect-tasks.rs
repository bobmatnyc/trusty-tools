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
//! `<checkout>/local/cache/shadow/` until the poller flip, except the two feed
//! verbs in their live mode (`TRUSTY_ARCHITECT_FEEDS_LIVE=1`, #14224); it is wired into
//! no poller, hook or schedule. `task-progress` computes the dashboard sync
//! it would start, but starts no process for it in the shadow phase
//! (#12292 item 3).
//! Test: `the_binary_refuses_outside_a_checkout`, `cli_writes_only_under_the_shadow_dir`,
//! `the_binary_starts_no_dashboard_sync`.

use std::io::Write;
use std::process::ExitCode;

use trusty_architect::SystemClock;
use trusty_architect::tasks::track::cli::{Deps, run};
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
    // #12294: shadow phase — the sync is not started until the poller flip (#12292 item 3)
    let mut sync = |_args: &[String]| {};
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
