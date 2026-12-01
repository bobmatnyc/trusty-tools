//! `trusty-architect-session effort-governor | effort-send | turn-active |
//! architect-idle | session-relaunch | self-clear | fleet-restart |
//! ctx-cycle`: the Rust port of `effort-governor.py`, `effort-send.sh`,
//! `turn-active.py`, `architect-idle.py`, `session-relaunch.sh`,
//! `self-clear.sh`, `fleet-restart.sh` and `ctx-cycle.py` (#12289).
//!
//! Why: the drop-in for the four scripts, one binary with a verb each.
//! What: finds the Architect checkout at or above the working directory (for
//! the default state, ledger and transcript paths; `EFFORT_STATE`,
//! `USAGE_LEDGER` or a transcript argument make it optional) and runs
//! `trusty_architect::session::cli::run_live` on the system clock. It sends
//! no keys and kills no server: each sending verb prints what it would send
//! (#12289 AC1).
//! Test: `the_binary_runs_the_verbs_that_need_no_tmux`, `the_binary_wires_the_dry_run_sender`.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use trusty_architect::SystemClock;
use trusty_architect::session::cli::run_live;
use trusty_architect::writers::find_checkout;

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let checkout = std::env::current_dir().ok().and_then(|d| find_checkout(&d));
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    let env = |k: &str| std::env::var(k).ok();
    let stdin = || {
        let mut buf = Vec::new();
        std::io::stdin().read_to_end(&mut buf).map(|_| buf)
    };
    let out = run_live(
        &argv,
        &SystemClock,
        &env,
        checkout.as_deref(),
        &home,
        &stdin,
    );
    // A closed pipe on the reader's side is not this program's failure.
    let _ = std::io::stdout().write_all(out.stdout.as_bytes());
    let _ = std::io::stderr().write_all(out.stderr.as_bytes());
    ExitCode::from(u8::try_from(out.code).unwrap_or(2))
}
