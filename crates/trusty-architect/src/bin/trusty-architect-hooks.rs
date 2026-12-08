//! `trusty-architect-hooks <hook> < hook.json`: the Rust port of the
//! Architect's per-turn hooks (#12291 W3c-3): `dash-footer-stop`,
//! `ilio-start`, `ilio-stop` and `pending-hook-dedupe`.
//!
//! Why: one binary for the ported hooks, so the cutover swaps one path per
//! hook command. No hook config names it yet; the `.sh` wrappers still run
//! the Python.
//! What: reads all of stdin, finds the Architect checkout at or above the
//! working directory, and runs [`cli::run`] on the system clock, with the
//! tmux pane lookup bounded at 5 s as `datg.py` bounds it. Prints the hook's
//! stdout and its warnings on stderr, and always exits 0 (fail open): a
//! panic or a non-UTF-8 argument prints nothing on stdout and one stderr
//! line. The named verbs write only under the checkout's
//! `local/shadow/hooks/`; with no verb, the `datg_start` rule (#12599 PR 3)
//! also writes `.trusty-mpm/datg-session-start.txt`, as `datg-hook.sh` does,
//! and (#12599 PR 5) ilio-stop and pending-hook-dedupe write where the
//! scripts write and start their Python children (`SystemEffects`), unless
//! `ARCHITECT_HOOKS_WRITES=shadow`.
//! #12599: with no verb it routes the payload on `hook_event_name` through
//! the data rules (`hooks::route`); a `session_name` rule reads the tmux
//! session lazily. PR 2: the `secondary_guard` rules read the environment
//! and owner name `trusty-architect-secondary-guard` reads; with no verb,
//! unreadable stdin goes to the router too (fail closed), and the guard's
//! deadline counts from the start of `main`.
//! Test: `the_binary_replays_one_golden_per_hook`,
//! `no_subcommand_stdin_routing_denies_ask_user_question`,
//! `secondary_guard_runs_on_routed_pre_tool`,
//! `unroutable_input_meets_the_guard_like_the_standalone_binary`,
//! `a_hung_tmux_lookup_still_denies_within_the_guard_deadline`,
//! `malformed_stdin_prints_nothing_and_exits_zero`,
//! `a_non_utf8_argument_prints_nothing_and_exits_zero`,
//! `a_panic_prints_nothing_and_one_stderr_line`.

use std::io::{Read, Write};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

use trusty_architect::hooks::cli::{self, Printed};
use trusty_architect::hooks::live_writes::SystemEffects;
use trusty_architect::hooks::route;
use trusty_architect::il_agent::cli::pane_session;
use trusty_architect::secondary::cli::Options;
use trusty_architect::writers::find_checkout;
use trusty_architect::{SystemClock, SystemTmux};

fn main() -> ExitCode {
    // #12599: the routed guard's deadline counts from here.
    let started = Instant::now();
    // #12291: fail permissive on a panic: silence the default hook's
    // multi-line report; `fail_open` prints one stderr line instead.
    std::panic::set_hook(Box::new(|_| {}));
    let out = cli::fail_open(|| hook(started));
    // A closed pipe on the reader's side is not this program's failure.
    let _ = std::io::stdout().write_all(out.stdout.as_bytes());
    let _ = std::io::stderr().write_all(out.stderr.as_bytes());
    ExitCode::SUCCESS
}

fn hook(started: Instant) -> Printed {
    // #12291: `args()` panics on a non-UTF-8 argument; read it lossily, so
    // it names no hook and takes the usage arm.
    let argv: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let mut stdin = Vec::new();
    let read = std::io::stdin()
        .read_to_end(&mut stdin)
        .map_err(|e| e.to_string());
    if let (Err(e), false) = (&read, argv.is_empty()) {
        // #12291: `json.load` raises OSError past every guard; the wrapper exits 0.
        return Printed {
            stdout: String::new(),
            stderr: format!("trusty-architect-hooks: cannot read stdin: {e}\n"),
        };
    }
    let cwd = std::env::current_dir().unwrap_or_default();
    let checkout = find_checkout(&cwd);
    let env = |k: &str| std::env::var(k).ok();
    let tmux = SystemTmux::new().with_timeout(Duration::from_secs(5));
    let pane = |p: &str| pane_session(&tmux, p);
    let deps = cli::Deps {
        env: &env,
        cwd: &cwd,
        checkout: checkout.as_deref(),
        clock: Arc::new(SystemClock),
        pane_session: &pane,
        effects: &SystemEffects,
    };
    if argv.is_empty() {
        // #12599: no verb routes the payload on `hook_event_name` by the rules.
        // #12599: a guarded lookup is capped at the guard's remaining budget.
        let session = |cap: Option<Duration>| {
            let bound = cap.map_or(Duration::from_secs(5), |c| c.min(Duration::from_secs(5)));
            route::tmux_session(&env, &SystemTmux::new().with_timeout(bound))
        };
        // #12599 PR 2: the guard reads what `trusty-architect-secondary-guard` reads.
        let guard = Options::from_process(checkout.clone());
        let r = route::Deps {
            hooks: &deps,
            session: &session,
            guard: &guard,
            started,
        };
        // #12599: unreadable stdin still meets a fail-closed guard.
        return route::run(
            read.as_ref()
                .map(|_| stdin.as_slice())
                .map_err(String::as_str),
            &r,
        );
    }
    cli::run(&argv, &stdin, &deps)
}
