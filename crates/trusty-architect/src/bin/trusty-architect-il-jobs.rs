//! `trusty-architect-il-jobs ctx-watch [...]`: the Rust port of the Intent
//! Ledger's scheduled jobs, one verb each (#12294; `il-cron` joins in W3e-2).
//!
//! Why: one binary for the il jobs, so the poller cutover swaps one path.
//! What: finds the Architect checkout at or above the working directory
//! (for the default paths; the script's variables make it optional) and
//! runs `trusty_architect::ctxwatch::cli::run` on the system clock with the
//! real `kill(pid, 0)` liveness. It sends no keys and is wired into no
//! poller or schedule.
//! Test: `the_binary_runs_ctx_watch`.

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use trusty_architect::SystemClock;
use trusty_architect::ctxwatch::cli::{Deps, live_pid, run};
use trusty_architect::writers::find_checkout;

const USAGE: &str = "usage: trusty-architect-il-jobs ctx-watch [--json] [--now ISO] [--no-state] [--session NAME]\n";

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let out = match argv.first().map(String::as_str) {
        Some("ctx-watch") => {
            let checkout = std::env::current_dir().ok().and_then(|d| find_checkout(&d));
            let home = std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_default();
            let env = |k: &str| std::env::var(k).ok();
            let deps = Deps {
                clock: &SystemClock,
                env: &env,
                checkout: checkout.as_deref(),
                home: &home,
                alive: &live_pid,
            };
            run(&argv[1..], &deps)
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
