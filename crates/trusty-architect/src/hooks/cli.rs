//! `trusty-architect-hooks <hook>`: one entry for the ported per-turn hooks
//! (#12291 W3c-3).
//!
//! Why: the cutover swaps each hook command for one binary path, so the four
//! ported scripts share one entry. Until then no hook config names it.
//! What: [`run`] takes the hook name, the hook JSON on stdin and [`Deps`],
//! runs the library port and returns the bytes to print. Exit is always 0,
//! as the scripts' `|| exit 0` wrappers make it: an unknown hook, no
//! checkout, or a hook error prints nothing on stdout and says why on
//! stderr. A warning goes to stderr, never stdout.
//!
//! Departures, each marked `// #12291:` at its site:
//! - the checkout is the one at or above the working directory (the scripts
//!   use their own location);
//! - a named verb writes only to [`shadow_dir`] (ilio-stop's files, the
//!   dedupe state, the live sources' overlay and escalation state, the
//!   footer-cycle counter); its
//!   ledger apply, model-case tick and dashboard sync do nothing. The router
//!   passes [`Writes::Live`] (#12599 PR 5, `live_writes`): the files the
//!   Python writes, at its paths, and the Python children it starts, through
//!   [`Deps::effects`];
//! - pending-hook-dedupe runs on [`NoSources`] by default, so it prints only
//!   the lines its own throttles make; `ARCHITECT_HOOKS_SOURCES=live`
//!   selects [`LiveSources`] (#12291 W3c-5); any other non-empty value but
//!   `none` is a warning and the default;
//! - the owner name comes from the Architect config, never a literal; a
//!   config that does not load is a warning and an unset name.
//!
//! Test: `tests/hooks_bin.rs`, `tests/hooks_live_sources.rs`, `tests/hooks_live_writes.rs`.

use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::Clock;
use crate::dashboard::pydb::{Kick, Options, footer_line};
use crate::hooks::live_sources::{KNOB, LiveDeps, LiveSources, Target};
use crate::hooks::live_writes::{Effects, Writes};
use crate::hooks::pending_output::{self, Sources};
use crate::hooks::py::PyErr;
use crate::hooks::{
    HookError, Outcome, dash_footer_stop, footer_cycle, ilio_start, ilio_stop, turn_record,
};
use crate::secondary::sender;

/// The hook names the binary takes, one per ported script.
pub const HOOKS: [&str; 4] = [
    "dash-footer-stop",
    "ilio-start",
    "ilio-stop",
    "pending-hook-dedupe",
];

/// The usage line, printed on stderr for a bad argument list.
pub const USAGE: &str = "usage: trusty-architect-hooks {dash-footer-stop|ilio-start|ilio-stop|pending-hook-dedupe} < hook.json";

/// What [`run`] reads besides argv and stdin.
pub struct Deps<'a> {
    /// The process environment.
    pub env: &'a dyn Fn(&str) -> Option<String>,
    /// The working directory.
    pub cwd: &'a Path,
    /// The Architect checkout at or above `cwd`, if any.
    pub checkout: Option<&'a Path>,
    /// The clock (`time.time()`).
    pub clock: Arc<dyn Clock + Send + Sync>,
    /// The tmux session of a pane (`datg._tmux_session`).
    pub pane_session: &'a dyn Fn(&str) -> Option<String>,
    /// #12599 PR 5: the Python children a live write starts (apply, tick, dashboard-db).
    pub effects: &'a dyn Effects,
}

/// What the binary prints; the exit code is always 0.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Printed {
    /// Standard output, byte for byte the script's.
    pub stdout: String,
    /// Standard error: the warnings, then the swallowed error, one per line.
    pub stderr: String,
}

/// `<checkout>/local/shadow/hooks`: every file the binary writes (#12291).
pub fn shadow_dir(checkout: &Path) -> PathBuf {
    checkout.join("local").join("shadow").join("hooks")
}

/// Why: the sibling modules `build_output` reads are not wired before the
/// cutover, and a hook must never write to the live queues before it.
/// What: every read is empty (`[]` pending, no state, level `""` which
/// normalizes to `pm`), every write and the model-case tick do nothing.
/// Test: `pending_hook_dedupe_matches_the_empty_golden`.
// #12291: the no-op sources; the Rust ports go behind `Sources` at the cutover.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoSources;

impl Sources for NoSources {
    fn record_signal(&self, _: f64) -> Result<(), PyErr> {
        Ok(())
    }
    fn sync_signal(&self, _: f64) -> Result<(), PyErr> {
        Ok(())
    }
    fn pending(&self) -> Result<String, PyErr> {
        Ok("[]".to_owned())
    }
    fn effective(&self, _: f64) -> Result<(String, String), PyErr> {
        Ok((String::new(), String::new()))
    }
    fn level(&self) -> Result<String, PyErr> {
        Ok(String::new())
    }
    // #13855: no user is known, so a secondary user reads `pm`.
    fn user_level(&self, _: &str) -> Result<String, PyErr> {
        Ok(String::new())
    }
    fn inject_block(&self, _: f64) -> Result<String, PyErr> {
        Ok(String::new())
    }
    fn resolve_names(&self, _: &str) -> Result<String, PyErr> {
        Ok(String::new())
    }
    fn intake(&self) -> Result<String, PyErr> {
        Ok(String::new())
    }
    fn remind_ready(&self) -> Result<bool, PyErr> {
        Ok(false)
    }
    fn remind_ack(&self, _: &str, _: f64) -> Result<(Vec<String>, Vec<String>), PyErr> {
        Ok((Vec::new(), Vec::new()))
    }
    fn remind_footer(&self, _: f64) -> Result<Option<String>, PyErr> {
        Ok(None)
    }
    fn stalled_line(&self) -> Result<String, PyErr> {
        Ok(String::new())
    }
    fn unasked_line(&self) -> Result<String, PyErr> {
        Ok(String::new())
    }
    fn tick(&self, _: f64) -> Result<(), PyErr> {
        Ok(())
    }
}

fn refused(e: HookError) -> Outcome {
    Outcome {
        stdout: String::new(),
        exit: 0,
        error: Some(e),
        warning: None,
    }
}

fn join(a: Option<String>, b: Option<String>) -> Option<String> {
    match (a, b) {
        (Some(a), Some(b)) => Some(format!("{a}\n{b}")),
        (a, b) => a.or(b),
    }
}

/// `owner_name` from the Architect config; a load error is a warning and `""`.
pub(crate) fn owner(
    checkout: &Path,
    env: &dyn Fn(&str) -> Option<String>,
) -> (String, Option<String>) {
    match crate::architect_config::load(checkout, env) {
        Ok(c) => (c.owner_name, None),
        // #12291: fail permissive, as an unset owner name does (fae3b7ba0b).
        Err(e) => (String::new(), Some(format!("hooks: config: {e}"))),
    }
}

fn footer(stdin: &[u8], checkout: &Path, deps: &Deps, writes: Writes) -> Outcome {
    let (name, warn) = owner(checkout, deps.env);
    // The footer reads the store only; no kick, no datg runs.
    let kick: Kick = Arc::new(|| Err("the Stop hook never kicks".to_owned()));
    let o = Options {
        checkout: checkout.to_path_buf(),
        cwd: deps.cwd.to_path_buf(),
        env: deps.env,
        clock: deps.clock.clone(),
        datg: PathBuf::from("datg"),
        kick,
        kick_timeout: Duration::from_secs(1),
    };
    let line = || footer_line(&o);
    // The footer-cycle counter, where `writes` says.
    let cycle = footer_cycle::state_path(checkout, writes);
    let ctx = dash_footer_stop::Context {
        env: deps.env,
        cwd: deps.cwd,
        owner_name: &name,
        footer: &line,
        cycle: Some(&cycle),
    };
    let mut out = dash_footer_stop::run(stdin, &ctx);
    out.warning = join(warn, out.warning);
    out
}

/// Where ilio-stop and the turn record write: the shadow, or
/// `ilio.ilio_dir()` (`$ILIO_DIR`, else `<checkout>/local/ilio`).
fn ilio_dir(checkout: &Path, deps: &Deps, writes: Writes) -> PathBuf {
    match writes {
        Writes::Shadow => shadow_dir(checkout).join("ilio"),
        // #12599 PR 5: `ilio.ilio_dir()`: `$ILIO_DIR` or `<checkout>/local/ilio`.
        Writes::Live => (deps.env)("ILIO_DIR")
            .filter(|d| !d.is_empty())
            .map_or_else(|| checkout.join("local").join("ilio"), PathBuf::from),
    }
}

/// Why: the router's `turn_record` built-in (#12599 AC1).
/// What: [`turn_record::run`] writing `turns.jsonl` to [`ilio_dir`]; no
/// checkout is its error.
/// Test: `a_routed_stop_appends_the_turn_record_line`.
pub(crate) fn record_turn(stdin: &[u8], deps: &Deps, writes: Writes) -> Outcome {
    let Some(checkout) = deps.checkout else {
        return refused(HookError::NoCheckout(deps.cwd.to_path_buf()));
    };
    let dir = ilio_dir(checkout, deps, writes);
    let ctx = turn_record::Context {
        env: deps.env,
        cwd: deps.cwd,
        dir: &dir,
        now: deps.clock.now_unix(),
        pane_session: deps.pane_session,
    };
    // #13875: the guard's request, if any, is live until the next prompt.
    let guarded = sender::recorded(sender::LIVE, checkout, deps.env);
    turn_record::run_guarded(stdin, guarded, &ctx)
}

fn stop(stdin: &[u8], checkout: &Path, deps: &Deps, writes: Writes) -> Outcome {
    let dir = ilio_dir(checkout, deps, writes);
    let apply = |text: &str| match writes {
        // #12291: no ledger apply in the shadow.
        Writes::Shadow => Ok(()),
        Writes::Live => deps.effects.apply_block(checkout, text),
    };
    let ctx = ilio_stop::Context {
        env: deps.env,
        cwd: deps.cwd,
        checkout,
        dir: &dir,
        now: deps.clock.now_unix(),
        pane_session: deps.pane_session,
        apply: &apply,
    };
    ilio_stop::run(stdin, &ctx)
}

fn pending(stdin: &[u8], checkout: &Path, deps: &Deps, writes: Writes) -> Outcome {
    let (name, warn) = owner(checkout, deps.env);
    let dir = shadow_dir(checkout);
    let (state, made) = match writes {
        // #12599 PR 5: the script's `STATE`; its save swallows OSError, so a
        // missing `inbox/` is no save and no line, as in the script.
        Writes::Live => (checkout.join("inbox").join("pending-hook-state.json"), None),
        // #12291: a missing shadow would make every throttle forget, so it
        // is made here and its failure named.
        Writes::Shadow => (
            dir.join("pending-hook-state.json"),
            std::fs::create_dir_all(&dir)
                .err()
                .map(|e| format!("hooks: {}: cannot create: {e}", dir.display())),
        ),
    };
    let ctx = pending_output::Context {
        state_path: &state,
        now: deps.clock.now_unix(),
        owner_name: &name,
    };
    // #13875: the guard's own prompt hook runs after this one.
    let staged = sender::staged_here(stdin, checkout, deps.env);
    // #12291 W3c-5: the live sources only behind the explicit knob.
    let (live, knob) = match (deps.env)(KNOB).as_deref() {
        Some("live") => (true, None),
        None | Some("" | "none") => (false, None),
        Some(v) => (
            false,
            Some(format!("hooks: {KNOB}={v}: use none or live; none used")),
        ),
    };
    let mut out = if live {
        let src = LiveSources::new(LiveDeps {
            checkout,
            cwd: deps.cwd,
            env: deps.env,
            clock: deps.clock.clone(),
            pane_session: deps.pane_session,
            target: match writes {
                Writes::Shadow => Target::Shadow(dir.clone()),
                Writes::Live => Target::Live(deps.effects),
            },
            owner: name.clone(),
        });
        let mut out = pending_output::run_guarded(stdin, staged, &src, &ctx);
        let notes = src.take_warnings();
        out.warning = join(out.warning, (!notes.is_empty()).then(|| notes.join("\n")));
        out
    } else {
        pending_output::run_guarded(stdin, staged, &NoSources, &ctx)
    };
    out.warning = join(join(join(warn, made), knob), out.warning);
    // `print(json.dumps(out))`: this script ends its line, the others do not.
    if !out.stdout.is_empty() {
        out.stdout.push('\n');
    }
    out
}

/// Why: the hook commands need one entry that never blocks a turn.
/// What: runs the hook `argv[0]` names over `stdin`. stdout is the hook's;
/// stderr carries its warning, then `trusty-architect-hooks: <hook>: <error>`
/// for a swallowed error. A bad argument list or no checkout prints nothing
/// on stdout and the reason on stderr. No arm exits non-zero.
/// Test: `the_binary_replays_one_golden_per_hook`,
/// `malformed_stdin_prints_nothing_and_exits_zero`,
/// `bad_arguments_and_no_checkout_fail_open`,
/// `a_blocked_shadow_reports_the_error_and_advances_nothing`,
/// `a_config_error_exempts_the_footer_with_a_warning`.
pub fn run(argv: &[String], stdin: &[u8], deps: &Deps) -> Printed {
    let name = match argv {
        [h] if HOOKS.contains(&h.as_str()) => h.as_str(),
        _ => "",
    };
    // #12599 PR 5: a named verb keeps the shadow.
    print(name, outcome(name, stdin, deps, Writes::Shadow))
}

/// The [`Outcome`] of the hook `name` (one of [`HOOKS`]; `""` is the usage
/// error), before it is printed; `writes` says where ilio-stop and
/// pending-hook-dedupe write.
// #12599: the routed hooks (`hooks::route`) run a built-in through here and
// read `error` for a fail-closed rule.
pub(crate) fn outcome(name: &str, stdin: &[u8], deps: &Deps, writes: Writes) -> Outcome {
    match (name, deps.checkout) {
        ("", _) => refused(HookError::Usage(USAGE.to_owned())),
        (_, None) => refused(HookError::NoCheckout(deps.cwd.to_path_buf())),
        ("ilio-start", Some(c)) => ilio_start::run(stdin, deps.env, c),
        ("dash-footer-stop", Some(c)) => footer(stdin, c, deps, writes),
        ("ilio-stop", Some(c)) => stop(stdin, c, deps, writes),
        (_, Some(c)) => pending(stdin, c, deps, writes),
    }
}

/// What [`run`] prints for `out`: its stdout, its warning, then the error.
pub(crate) fn print(name: &str, out: Outcome) -> Printed {
    let mut stderr = out.warning.map(|w| format!("{w}\n")).unwrap_or_default();
    if let Some(e) = out.error {
        let label = if name.is_empty() { "" } else { ": " };
        stderr.push_str(&format!("trusty-architect-hooks: {name}{label}{e}\n"));
    }
    Printed {
        stdout: out.stdout,
        stderr,
    }
}

/// The text of a panic payload: the `&str` or `String` `panic!` carries.
fn panic_text(payload: &(dyn Any + Send)) -> &str {
    payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("non-string panic payload")
}

/// Why: the hooks binary fails permissive on every path (#12291 owner
/// contract); a panic would otherwise exit 101 with a report on stderr.
/// What: runs `f`; on a panic returns empty stdout and one stderr line,
/// `trusty-architect-hooks: panic: <message>` with newlines folded to
/// spaces. The caller silences the default panic hook so that line is the
/// only one. State `f` touched is dropped, so unwind safety is asserted.
/// Test: `a_panic_prints_nothing_and_one_stderr_line`.
// #12291: the binary's catch_unwind, as `trusty-architect-inbox` wraps its hook.
pub fn fail_open(f: impl FnOnce() -> Printed) -> Printed {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|payload| Printed {
        stdout: String::new(),
        stderr: format!(
            "trusty-architect-hooks: panic: {}\n",
            panic_text(&*payload).replace(['\r', '\n'], " ")
        ),
    })
}
