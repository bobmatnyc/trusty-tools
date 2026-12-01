//! `trusty-architect-il-jobs <verb> [...]`: the Rust port of the Intent
//! Ledger's scheduled jobs, one verb each (#12294): `ctx-watch` (W3e-1),
//! `il-archive` (W3e-2).
//!
//! Why: one binary for the il jobs, so the poller cutover swaps one path.
//! What: finds the Architect checkout at or above the working directory
//! (for the default paths; the scripts' variables and options make it
//! optional) and runs the verb's `cli::run` on the system clock: ctx-watch
//! with the real `kill(pid, 0)` liveness, il-archive with this process's
//! environment for the memory command. It sends no keys and is wired into
//! no poller or schedule.
//! Test: `the_binary_runs_ctx_watch`, `the_binary_runs_il_archive`.

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use trusty_architect::SystemClock;
use trusty_architect::ctxwatch::cli::{Deps, live_pid, run};
use trusty_architect::ilarchive;
use trusty_architect::writers::find_checkout;

const USAGE: &str = "usage: trusty-architect-il-jobs ctx-watch [--json] [--now ISO] [--no-state] [--session NAME]\n       trusty-architect-il-jobs il-archive [--root ROOT] [--projects-dir DIR] {dashboard,pm-ledger} ...\n";

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let cwd = std::env::current_dir().ok();
    let checkout = cwd.as_deref().and_then(find_checkout);
    let env = |k: &str| std::env::var(k).ok();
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
