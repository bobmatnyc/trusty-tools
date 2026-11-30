//! `trusty-architect-share-requests`: the Rust port of `share_requests.py` (W1b).
//!
//! Why: the drop-in for `python3 scripts/share_requests.py ...`, the command
//! the Architect closes queued brief shares with.
//! What: the inbox is `SUPERVISOR_INBOX_DIR`, else `<cwd>/inbox`, and the
//! share log `SHARE_LOG`, else `<cwd>/local/share-log.jsonl` (callers run
//! from the Architect checkout, the script's repo root); then
//! `trusty_architect::share::requests_cli::run` on the system clock. An
//! argument that is not UTF-8 is read lossily.
//! Test: `share_requests_binary_lists_an_empty_inbox`.

use std::io::Write;
use std::process::ExitCode;

use trusty_architect::share::requests::{inbox_dir, log_path};
use trusty_architect::share::requests_cli::{Options, run};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let cwd = std::env::current_dir().unwrap_or_else(|_| ".".into());
    let env = |k: &str| std::env::var(k).ok();
    let now = || chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let opts = Options {
        inbox: inbox_dir(&cwd, &env),
        log: log_path(&cwd, &env),
        now: &now,
    };
    let out = run(&args, &opts);
    // A closed pipe on the reader's side is not this program's failure.
    let _ = std::io::stdout().write_all(out.stdout.as_bytes());
    let _ = std::io::stderr().write_all(out.stderr.as_bytes());
    ExitCode::from(u8::try_from(out.code).unwrap_or(1))
}
