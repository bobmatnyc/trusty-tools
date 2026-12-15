//! `trusty-architect-inbox`: the Rust port of the inbox scripts (#12288).
//!
//! Why: one binary replaces `notify-supervisor.sh` (the hook), `pm-notify.sh`,
//! `install-notify-hook.sh` and the cursor verbs of `pm_intake.py`.
//! What: `notify-supervisor [--inbox DIR]` reads the hook payload from stdin
//! (3 s bound) and always exits 0 with nothing printed; `pm-digest [ARGS]`
//! is `pm-digest.py ARGS` (#12301, `inbox::digest::run`); every other command
//! goes to `trusty_architect::inbox::cli::run` with the process environment,
//! the system clock, this binary as the hook command, and the escalation
//! sync over the sibling `trusty-architect-dashboard-db`. The Architect
//! checkout is the nearest directory at or above the working directory
//! holding `ARCHITECT.md`.
//! Test: `tests/inbox_parity.rs`.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use trusty_architect::dashboard::Store;
use trusty_architect::dashboard::ids::{ID_COLLECTIONS, free_count};
use trusty_architect::dashboard::store::Format;
use trusty_architect::inbox::cli::{Options, run};
use trusty_architect::inbox::escalate::DbCommandSync;
use trusty_architect::inbox::hook::{HookEnv, hook_command, notify_supervisor};
use trusty_architect::profiles::{RunReply, Runner, SystemRunner};
use trusty_architect::writers::find_checkout;
use trusty_architect::{Clock, SystemClock};

/// The fleet's Architect session, the summary item's fallback session (#12277).
const ARCHITECT_SESSION: &str = "tm-architect";

fn env(k: &str) -> Option<String> {
    std::env::var(k).ok()
}

fn stdin_bounded(limit: Duration) -> Vec<u8> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = std::io::stdin().read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    rx.recv_timeout(limit).unwrap_or_default()
}

fn tmux(a: &[&str]) -> Option<String> {
    let mut argv = vec!["tmux".to_owned()];
    argv.extend(a.iter().map(|s| (*s).to_owned()));
    match SystemRunner.run(&argv, None, Duration::from_secs(2)) {
        RunReply::Done {
            code: 0, stdout, ..
        } => Some(stdout),
        _ => None,
    }
}

fn hook(args: &[String]) {
    let inbox = args
        .iter()
        .position(|a| a == "--inbox")
        .and_then(|i| args.get(i + 1))
        .map(PathBuf::from);
    let payload = stdin_bounded(Duration::from_secs(3));
    let has_tmux =
        env("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join("tmux").is_file()));
    let h = HookEnv {
        env: &env,
        inbox,
        now: SystemClock.now_unix(),
        has_tmux,
        tmux: &tmux,
    };
    notify_supervisor(&payload, &h);
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("notify-supervisor") {
        // Fail open: a panic in the hook must never fail the watched session.
        let _ = std::panic::catch_unwind(|| hook(&args[1..]));
        return ExitCode::SUCCESS;
    }
    let checkout = std::env::current_dir()
        .ok()
        .as_deref()
        .and_then(find_checkout);
    // #12301 wire-2: `pm-digest [ARGS]` answers `pm-digest.py ARGS`.
    if args.first().map(String::as_str) == Some("pm-digest") {
        let now = SystemClock.now_unix();
        let out = trusty_architect::inbox::digest::run(&args[1..], &env, checkout.as_deref(), now);
        let _ = std::io::stdout().write_all(out.stdout.as_bytes());
        let _ = std::io::stderr().write_all(out.stderr.as_bytes());
        return ExitCode::from(u8::try_from(out.code).unwrap_or(2));
    }
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("trusty-architect-inbox"));
    let db = exe.with_file_name("trusty-architect-dashboard-db");
    let root = env("DASHBOARD_ROOT")
        .filter(|r| !r.is_empty())
        .map(PathBuf::from)
        .or_else(|| checkout.as_ref().map(|c| c.join("local/owner-queue")));
    let format = if env("DASHBOARD_FORMAT").as_deref() == Some("jsonl") {
        Format::Jsonl
    } else {
        Format::Dir
    };
    let free = || {
        let root = root.clone()?;
        Store::new(root, format)
            .snapshot(&ID_COLLECTIONS)
            .ok()
            .map(|s| free_count(&s, 'A'))
    };
    let warn = |m: &str| eprintln!("{m}");
    let sync = DbCommandSync {
        prefix: vec![db.to_string_lossy().into_owned()],
        free_ids: &free,
        runner: &SystemRunner,
        architect: ARCHITECT_SESSION.to_owned(),
        warn: &warn,
    };
    let hook_cmd = |inbox: &Path| hook_command(&exe, inbox);
    let environ = std::env::vars_os()
        .map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.to_string_lossy().into_owned(),
            )
        })
        .collect();
    let opts = Options {
        checkout,
        environ,
        clock: Arc::new(SystemClock),
        hook_command: &hook_cmd,
        sync: &sync,
    };
    let out = run(&args, &opts);
    // A closed pipe on the reader's side is not this program's failure.
    let _ = std::io::stdout().write_all(out.stdout.as_bytes());
    let _ = std::io::stderr().write_all(out.stderr.as_bytes());
    ExitCode::from(u8::try_from(out.code).unwrap_or(2))
}
