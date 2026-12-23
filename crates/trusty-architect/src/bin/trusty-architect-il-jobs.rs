//! `trusty-architect-il-jobs <verb> [...]`: the Rust port of the Intent
//! Ledger's scheduled jobs, one verb each (#12294): `ctx-watch` (W3e-1),
//! `il-archive` and `il-cron` (W3e-2), `il-dashboard-sync` (W3e-3), and the IL reader `hydrate`
//! (#12290 W3b-1). #12087 adds `runtime-selftest`, the poller's 300 s job.
//!
//! Why: one binary for the il jobs, so the poller cutover swaps one path.
//! What: finds the Architect checkout at or above the working directory
//! (for the default paths; the scripts' variables and options make it
//! optional) and runs the verb's `cli::run` on the system clock: ctx-watch
//! with the real `kill(pid, 0)` liveness, il-archive with this process's
//! environment for the memory command, il-cron with this process's
//! environment for its jobs and, when `DATG_CMD` / `IL_ARCHIVE_CMD` are
//! unset, the sibling `trusty-architect-il` and this binary's `il-archive`
//! verb; hydrate with the sibling `trusty-architect-il` and
//! `trusty-architect-dashboard-db` when `DATG_CMD` / `DASHBOARD_DB_CMD` are
//! unset; il-dashboard-sync with the sibling `trusty-architect-il` and
//! `trusty-architect-dashboard-db` when `DATG_CMD` / `DASHBOARD_DB_CMD` are
//! unset; runtime-selftest with those siblings, this binary's
//! `il-dashboard-sync` and the dashboard on port 7890, its canary only with
//! `--canary-root DIR`. It sends no keys and is wired into no poller or schedule.
//! Test: `the_binary_runs_ctx_watch`, `the_binary_runs_il_archive`,
//! `the_binary_runs_il_cron`, `the_binary_runs_hydrate`, `the_binary_runs_il_dashboard_sync`,
//! `shipped_runtime_selftest_reports_and_writes_state`.

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use trusty_architect::SystemClock;
use trusty_architect::ctxwatch::cli::{Deps, live_pid, run};
use trusty_architect::writers::{find_checkout, no_checkout};
use trusty_architect::{bootstrap, ilarchive, ilcron, ilsync, runtime_selftest};

const USAGE: &str = "usage: trusty-architect-il-jobs ctx-watch [--json] [--now ISO] [--no-state] [--session NAME]\n       trusty-architect-il-jobs il-archive [--root ROOT] [--projects-dir DIR] {dashboard,pm-ledger} ...\n       trusty-architect-il-jobs il-cron [--dry-run] [--force] [--now ISO] [--list]\n       trusty-architect-il-jobs il-dashboard-sync [--dry-run] [--il-project P] [--pm-sweep] [--pm-root R] [--tasks-db DB] [--root ROOT]\n       trusty-architect-il-jobs hydrate [--since SINCE] [--json] [--max-lines N]\n       trusty-architect-il-jobs runtime-selftest [--only ONLY] [--no-state] [--canary-root DIR]\n";

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let cwd = std::env::current_dir().ok();
    let checkout = cwd.as_deref().and_then(find_checkout);
    let env = |k: &str| std::env::var(k).ok();
    // #12294: the defaults are the Rust ports beside this binary, as the
    // scripts' are the Python scripts beside them.
    let exe = std::env::current_exe().ok();
    let sibling = |name: &str| {
        exe.as_ref()
            .and_then(|e| e.parent())
            .map(|d| vec![d.join(name).to_string_lossy().into_owned()])
            .unwrap_or_default()
    };
    let out = match argv.first().map(String::as_str) {
        Some("ctx-watch") => {
            let home = std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_default();
            let deps = Deps {
                clock: &SystemClock,
                env: &env,
                checkout: checkout.as_deref(),
                home: &home,
                alive: &live_pid,
            };
            run(&argv[1..], &deps)
        }
        Some("il-archive") => {
            let environ: Vec<(String, String)> = std::env::vars().collect();
            let cwd = cwd.unwrap_or_default();
            let deps = ilarchive::cli::Deps {
                clock: Arc::new(SystemClock),
                env: &env,
                environ: &environ,
                checkout: checkout.as_deref(),
                cwd: &cwd,
            };
            ilarchive::cli::run(&argv[1..], &deps)
        }
        Some("il-cron") => {
            let environ: Vec<(String, String)> = std::env::vars().collect();
            let me = exe
                .as_ref()
                .map(|e| vec![e.to_string_lossy().into_owned(), "il-archive".to_owned()])
                .unwrap_or_default();
            let deps = ilcron::cli::Deps {
                clock: &SystemClock,
                env: &env,
                environ: &environ,
                checkout: checkout.as_deref(),
                // #13693: the il port takes `datg` first, as #12294 did for the dashboard sync.
                datg: bootstrap::il_datg_default(exe.as_deref()),
                archive: me,
            };
            ilcron::cli::run(&argv[1..], &deps)
        }
        Some("il-dashboard-sync") => {
            // #12294: DATG_CMD and DASHBOARD_DB_CMD default to the Rust ports, not the sibling scripts.
            let environ: Vec<(String, String)> = std::env::vars().collect();
            let deps = ilsync::cli::Deps {
                clock: &SystemClock,
                env: &env,
                environ: &environ,
                checkout: checkout.as_deref(),
                // #12294: trusty-architect-il takes the program name (`datg`) as its first argument.
                datg: {
                    let mut il = sibling("trusty-architect-il");
                    if !il.is_empty() {
                        il.push("datg".to_owned());
                    }
                    il
                },
                dashboard: sibling("trusty-architect-dashboard-db"),
                lock_wait: ilsync::LOCK_WAIT,
                prefix: ilsync::PREFIX,
            };
            ilsync::cli::run(&argv[1..], &deps)
        }
        Some("hydrate") => {
            // #12290: DATG_CMD and DASHBOARD_DB_CMD default to the Rust ports, not the sibling scripts.
            let environ: Vec<(String, String)> = std::env::vars().collect();
            let deps = bootstrap::hydrate::cli::Deps {
                clock: &SystemClock,
                env: &env,
                environ: &environ,
                checkout: checkout.as_deref(),
                // #13693: the il port takes `datg` first, as #12294 did for the dashboard sync.
                datg: bootstrap::il_datg_default(exe.as_deref()),
                dashboard: sibling("trusty-architect-dashboard-db"),
            };
            bootstrap::hydrate::cli::run(&argv[1..], &deps)
        }
        Some("runtime-selftest") => {
            let Some(checkout) = checkout.as_deref() else {
                let out = no_checkout("runtime-selftest", "");
                let _ = std::io::stderr().write_all(out.stderr.as_bytes());
                return ExitCode::from(1);
            };
            let opts = runtime_selftest::Options {
                checkout,
                env: &env,
                clock: &SystemClock,
                commands: runtime_selftest::Commands {
                    datg: bootstrap::il_datg_default(exe.as_deref()),
                    dashboard_db: sibling("trusty-architect-dashboard-db"),
                    sync: exe
                        .iter()
                        .map(|e| e.to_string_lossy().into_owned())
                        .chain(["il-dashboard-sync".to_owned()])
                        .collect(),
                    python: "python3".to_owned(),
                    ps: ["ps", "-axo", "command"].map(str::to_owned).to_vec(),
                },
                http: runtime_selftest::live_dashboard(),
                limits: runtime_selftest::Limits::default(),
                prefix: ilsync::PREFIX,
            };
            runtime_selftest::run(&argv[1..], &opts)
        }
        _ => {
            let _ = std::io::stderr().write_all(USAGE.as_bytes());
            return ExitCode::from(2);
        }
    };
    // A closed pipe on the reader's side is not this program's failure.
    let _ = std::io::stdout().write_all(out.stdout.as_bytes());
    let _ = std::io::stderr().write_all(out.stderr.as_bytes());
    ExitCode::from(u8::try_from(out.code).unwrap_or(2))
}
