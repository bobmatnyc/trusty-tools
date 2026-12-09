//! `trusty-architect-dream-catchup`: the Rust port of `dream_catchup.py` (#12285).
//!
//! Why: the drop-in for the script the poller's `dream` alert names.
//! What: forwards argv to `trusty_architect::briefs::dream_cli::run` with the
//! process environment and the system clock; the Architect checkout is the
//! nearest directory at or above the working directory holding `ARCHITECT.md`.
//! Test: `dream_cli_matches_python_goldens` (tests/briefs_parity.rs).

use std::io::Write;
use std::process::ExitCode;
use std::sync::Arc;

use trusty_architect::SystemClock;
use trusty_architect::briefs::dream_cli::{Options, run};
use trusty_architect::writers::find_checkout;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let checkout = std::env::current_dir()
        .ok()
        .as_deref()
        .and_then(find_checkout);
    let environ = std::env::vars_os()
        .map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.to_string_lossy().into_owned(),
            )
        })
        .collect();
    let out = run(
        &args,
        &Options {
            checkout,
            environ,
            clock: Arc::new(SystemClock),
        },
    );
    // A closed pipe on the reader's side is not this program's failure.
    let _ = std::io::stdout().write_all(out.stdout.as_bytes());
    let _ = std::io::stderr().write_all(out.stderr.as_bytes());
    ExitCode::from(u8::try_from(out.code).unwrap_or(2))
}
