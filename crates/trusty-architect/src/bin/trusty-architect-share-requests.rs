//! `trusty-architect-share-requests`: the Rust port of `share_requests.py` (W1b).
//!
//! Why: the drop-in for `python3 scripts/share_requests.py ...`, the command
//! the Architect closes queued brief shares with.
//! What: the inbox is `SUPERVISOR_INBOX_DIR`, else `<checkout>/inbox`, and
//! the share log `SHARE_LOG`, else `<checkout>/local/share-log.jsonl`, where
//! the checkout is the nearest directory at or above the working directory
//! holding `ARCHITECT.md`; a default with no checkout found exits 1 and
//! touches nothing (#12279, as #12073). Then
//! `trusty_architect::share::requests_cli::run` on the system clock. An
//! argument that is not UTF-8 is read lossily.
//! #12296 W3g: `doc-sync ARGS` runs the `doc_sync.py` port instead, in
//! shadow mode (`share::doc_sync::cli::shadow`: every write under
//! `<checkout>/local/cache/shadow/doc-sync`, the live registry only read).
//! Test: `share_requests_binary_lists_an_empty_inbox`,
//! `doc_sync_binary_writes_only_the_shadow`,
//! `share_requests_binary_refuses_outside_a_checkout`,
//! `share_requests_binary_defaults_into_the_checkout`.

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use trusty_architect::share::doc_sync::cli as doc_sync;
use trusty_architect::share::requests::{inbox_dir, log_path};
use trusty_architect::share::requests_cli::{Options, run};
use trusty_architect::writers::{Outcome, checkout_from_cwd};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let env = |k: &str| std::env::var(k).ok();
    if args.first().map(String::as_str) == Some("doc-sync") {
        return run_doc_sync(&args[1..], env("DOC_SYNC_DIR").as_deref());
    }
    let set = |k: &str| env(k).is_some_and(|v| !v.is_empty());
    // #12279: the script's defaults sit under its own checkout, never the
    // working directory; with no checkout, refuse before any file or lock.
    let checkout = if set("SUPERVISOR_INBOX_DIR") && set("SHARE_LOG") {
        PathBuf::new()
    } else {
        match checkout_from_cwd(
            "share_requests.py",
            "; set SUPERVISOR_INBOX_DIR and SHARE_LOG",
        ) {
            Ok((_, root)) => root,
            Err(refused) => return finish(&refused),
        }
    };
    let now = || chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let opts = Options {
        inbox: inbox_dir(&checkout, &env),
        log: log_path(&checkout, &env),
        now: &now,
    };
    finish(&run(&args, &opts))
}

/// #12296: `doc-sync ARGS` over the shadow data dir of the checkout.
fn run_doc_sync(args: &[String], live_dir: Option<&str>) -> ExitCode {
    let root = match checkout_from_cwd("doc_sync.py", "") {
        Ok((_, root)) => root,
        Err(refused) => return finish(&refused),
    };
    let now = || chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let ds = match doc_sync::shadow(&root, live_dir, &now) {
        Ok(ds) => ds,
        Err(e) => {
            let refused = Outcome {
                stdout: String::new(),
                stderr: format!("doc_sync: {e}\n"),
                code: 1,
            };
            return finish(&refused);
        }
    };
    let pandoc = |cmd: &[String]| -> std::io::Result<i32> {
        let (exe, rest) = cmd.split_first().ok_or(std::io::ErrorKind::InvalidInput)?;
        let status = std::process::Command::new(exe).args(rest).status()?;
        Ok(status.code().unwrap_or(1))
    };
    finish(&doc_sync::run(args, &ds, &pandoc))
}

fn finish(out: &Outcome) -> ExitCode {
    // A closed pipe on the reader's side is not this program's failure.
    let _ = std::io::stdout().write_all(out.stdout.as_bytes());
    let _ = std::io::stderr().write_all(out.stderr.as_bytes());
    ExitCode::from(u8::try_from(out.code).unwrap_or(1))
}
