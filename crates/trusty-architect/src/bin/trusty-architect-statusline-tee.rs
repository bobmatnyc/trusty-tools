//! `trusty-architect-statusline-tee`: the Rust port of `statusline-tee.sh` (#12030 P3a).
//!
//! Why: the drop-in for the Architect's `statusLine.command` once the
//! replay gate passes; the live command is not switched in this slice.
//! What: resolves the paths from the environment with the working
//! directory as the checkout (the script's `<scripts>/..`), then runs
//! `trusty_architect::statusline_tee::run` on stdin with the arguments as
//! raw bytes and exits with tm's code.
//! Test: `test_statusline_tee_caches_and_passes_through`,
//! `statusline_tee_recordings_replay_clean_against_the_port`.

use std::ffi::OsString;
use std::process::ExitCode;

use trusty_architect::statusline_tee::{Paths, run};

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let cwd = std::env::current_dir().unwrap_or_else(|_| ".".into());
    let paths = Paths::resolve(&|k| std::env::var_os(k), &cwd);
    let code = run(
        &args,
        &paths,
        &mut std::io::stdin().lock(),
        std::process::id(),
    );
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}
