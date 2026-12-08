//! `trusty-architect-mcp serve|reply|show|list|ack`: the Rust port of
//! `architect-mcp.py` (#12300 W4c), the Architect's local stdio MCP bridge.
//!
//! Why: the script stays as a stub that execs this binary with its argv,
//! stdio and exit code passed through (AC3), so a new MCP client gets the
//! port while the 30+ running server processes keep the old code until
//! their sessions restart. No network listener (ADR-0032).
//! What: the Architect checkout is `ARCHITECT_PROJECT_DIR` (the stub sets it
//! to its own checkout, the script's `ROOT`), else the nearest directory at
//! or above the working directory holding `ARCHITECT.md`. The status
//! commands are `DATG_CMD` / `DASHBOARD_DB_CMD`, else the sibling
//! `trusty-architect-il` and `trusty-architect-dashboard-db`; a variable
//! that does not split refuses, exit 1. Runs
//! `trusty_architect::mcp::cli::run` on the system clock with a
//! `/dev/urandom` nonce, on the process's own stdin, stdout and stderr.
//! Test: `tests/mcp_stub.rs` (the stub execs this binary),
//! `tests/replay_architect_mcp.rs` (the recorded sessions, through the
//! replay entry that shares `cli::run`).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use trusty_architect::SystemClock;
use trusty_architect::mcp::{Deps, cli, default_verifier, live_status, random_nonce};
use trusty_architect::writers::find_checkout;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let env = |k: &str| std::env::var(k).ok();
    // #12300: the stub passes the script's ROOT; a direct run looks above the cwd.
    let checkout = env("ARCHITECT_PROJECT_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok().and_then(|d| find_checkout(&d)));
    let bin_dir = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(Path::to_path_buf));
    let status = match live_status(&env, bin_dir.as_deref()) {
        Ok(s) => s,
        Err(e) => {
            let _ = std::io::stderr().write_all(e.as_bytes());
            return ExitCode::from(1);
        }
    };
    let clock = SystemClock;
    let deps = Deps {
        env: &env,
        checkout,
        status,
        clock: &clock,
        nonce: &random_nonce,
        // #13006: `~/.cargo/bin/ta`, by absolute path.
        verifier: default_verifier(),
    };
    let mut input = std::io::stdin().lock();
    let mut out = std::io::stdout().lock();
    let mut err = std::io::stderr();
    let code = cli::run(&args, &mut input, &mut out, &mut err, &deps);
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}
