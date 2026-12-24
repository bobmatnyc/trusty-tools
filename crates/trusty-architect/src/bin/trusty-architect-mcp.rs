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
//! replay entries that share `cli::run` and `cli::run_process`).

use std::process::ExitCode;

use trusty_architect::SystemClock;
use trusty_architect::mcp::{cli, random_nonce};

fn main() -> ExitCode {
    // #13503: the wiring lives in `cli::run_process`; only the clock and nonce are chosen here.
    let code = cli::run_process(&SystemClock, &random_nonce);
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}
