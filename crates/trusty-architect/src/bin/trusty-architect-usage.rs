//! `trusty-architect-usage`: the Rust port of `usage.py`'s command line
//! (#12030 P3c3).
//!
//! Why: the drop-in for `usage.py summary | plan | sample | ingest |
//! invalidate` once the parity goldens pass.
//! What: forwards argv, stdin and the clock to
//! `trusty_architect::poller::steps::usage::cli::run`. The paths are
//! `usage.py`'s (`USAGE_LEDGER`, `USAGE_STATUSLINE_CACHE`,
//! `USAGE_CLAUDE_JSON`, `SUPERVISOR_INBOX_DIR`, `CLAUDE_CONFIG_DIR`), with
//! the defaults under the Architect checkout at or above the working
//! directory; with no checkout it exits 1 and touches nothing (#12073).
//! Test: `shipped_usage_invalidate_marks_the_row_and_exits_by_count`.

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use trusty_architect::poller::steps::usage::{UsagePaths, UtcTime, cli};
use trusty_architect::writers::{Outcome, checkout_from_cwd};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let root = match checkout_from_cwd("usage.py", "") {
        Ok((_, root)) => root,
        Err(refused) => return finish(&refused),
    };
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    let get = |k: &str| std::env::var(k).ok();
    let fail = |line: String| Outcome {
        stdout: String::new(),
        stderr: format!("usage.py: {line}\n"),
        code: 1,
    };
    let paths = match UsagePaths::from_env(&root, &home, &get) {
        Ok(p) => p,
        Err(e) => return finish(&fail(e.to_string())),
    };
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64());
    let now = match UtcTime::from_unix(secs) {
        Ok(t) => t,
        Err(e) => return finish(&fail(e.to_string())),
    };
    let mut stdin = std::io::stdin();
    finish(&cli::run(&args, &mut stdin, &paths, now))
}

fn finish(out: &Outcome) -> ExitCode {
    // A closed pipe on the reader's side is not this program's failure.
    let _ = std::io::stdout().write_all(out.stdout.as_bytes());
    let _ = std::io::stderr().write_all(out.stderr.as_bytes());
    ExitCode::from(u8::try_from(out.code).unwrap_or(2))
}
