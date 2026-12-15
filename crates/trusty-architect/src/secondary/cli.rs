//! `secondary-guard.sh` / `secondary-guard.py`'s command line (#12286).
//!
//! Why: the hooks run `secondary-guard.sh pre-tool --role ...` and
//! `... prompt`; the skill runs `secondary-guard.py reply-check` and `begin`;
//! one binary replaces both scripts with the same arguments and output.
//! What: [`run`] takes argv, a stdin reader and [`Options`]. `pre-tool`
//! follows the wrapper: with no `current.json` it allows at once (Dc6),
//! else it runs the guard under `SECONDARY_GUARD_TIMEOUT` seconds (default
//! 4) and turns a nonzero exit, a panic or a timeout into the SU-20 deny.
//! Every other command follows the `.py` (its stderr is kept). The users
//! directory is `SECONDARY_USERS_DIR`, else `<checkout>/local/users`; the
//! clock is `SECONDARY_GUARD_NOW` when set.
//! Departures (#12286): with no users directory (no variable, no checkout)
//! `pre-tool` denies and `begin`, `reply-check` and `sweep` exit 1, where the
//! script always had its own checkout; `reply-check` needs the checkout for
//! the owner profile and exits 1 without it; an uncaught exception prints
//! the traceback's last line only.
//! Test: `secondary_cli_matches_python_goldens` (tests/secondary_parity.rs),
//! `pre_tool_denies_on_timeout`, `missing_users_dir_messages_name_the_setting`.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use super::audit::audit;
use super::decide::{Decision, Guard, Role, call_text, decide};
use super::intake::{Inbound, begin, on_prompt};
use super::pyerr::PyErr;
use super::reply::{reply_check, sweep};
use super::time::{Stamp, parse_ts};
use super::{fsio, session};
use crate::argparse::{Args, HELP, Opt};
use crate::argparse_sub::{self, Cli, Cmd, Sub};
use crate::pyjson_load::{PyValue, loads};
use crate::pyval::dumps;
use crate::writers::{Outcome, no_checkout, outcome};

const PROG: &str = "secondary-guard.py";
/// The wrapper's own deny line (`secondary-guard.sh`), byte for byte.
pub const WRAPPER_DENY: &str = "{\"hookSpecificOutput\":{\"hookEventName\":\"PreToolUse\",\"permissionDecision\":\"deny\",\"permissionDecisionReason\":\"secondary-guard: SU-20 guard failed or timed out, denied\"}}\n";
/// #12286: what a missing users directory lacks, named in the pre-tool deny
/// reason and the held-reply message so the user knows what to set.
const NO_USERS_DIR: &str = "no users directory (set SECONDARY_USERS_DIR)";

/// What the caller supplies besides argv and stdin.
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// The environment the script would read (`SECONDARY_*`, `TM_SESSION_NAME`, `TMUX_PANE`).
    pub environ: Vec<(String, String)>,
    /// The Architect checkout (`ARCHITECT.md` at or above the working directory), if any.
    pub checkout: Option<PathBuf>,
    /// The owner's name for the SU-8 and SU-22 deny reasons (instance config).
    pub owner: String,
}

impl Options {
    /// A set, non-empty variable (`os.environ.get(k)` read for truth).
    pub(crate) fn env(&self, key: &str) -> Option<&str> {
        self.environ
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
            .filter(|v| !v.is_empty())
    }
}

/// Reads stdin when a command needs it.
pub type ReadStdin<'a> = &'a mut dyn FnMut() -> Result<Vec<u8>, String>;

const fn val(long: &'static str) -> Opt {
    Opt {
        long,
        short: None,
        value: true,
    }
}

const NAMES: [&str; 5] = ["pre-tool", "prompt", "reply-check", "begin", "sweep"];
const TOP_USAGE: &str =
    "usage: secondary-guard.py [-h] {pre-tool,prompt,reply-check,begin,sweep} ...\n";
const TOP_HELP: &str =
    "usage: secondary-guard.py [-h] {pre-tool,prompt,reply-check,begin,sweep} ...

positional arguments:
  {pre-tool,prompt,reply-check,begin,sweep}

options:
  -h, --help            show this help message and exit
";
const PRE_USAGE: &str = "usage: secondary-guard.py pre-tool [-h] [--role {architect,pm}]\n";
const PRE_HELP: &str = "usage: secondary-guard.py pre-tool [-h] [--role {architect,pm}]

options:
  -h, --help            show this help message and exit
  --role {architect,pm}
";
const PROMPT_USAGE: &str = "usage: secondary-guard.py prompt [-h]\n";
const PROMPT_HELP: &str = "usage: secondary-guard.py prompt [-h]

options:
  -h, --help  show this help message and exit
";
const REPLY_USAGE: &str = "usage: secondary-guard.py reply-check [-h] --user USER\n";
const REPLY_HELP: &str = "usage: secondary-guard.py reply-check [-h] --user USER

options:
  -h, --help   show this help message and exit
  --user USER
";
const BEGIN_USAGE: &str = "usage: secondary-guard.py begin [-h] --user USER --channel CHANNEL
                                --space SPACE --request-id REQUEST_ID
                                --text TEXT
";
const BEGIN_HELP: &str = "usage: secondary-guard.py begin [-h] --user USER --channel CHANNEL
                                --space SPACE --request-id REQUEST_ID
                                --text TEXT

options:
  -h, --help            show this help message and exit
  --user USER
  --channel CHANNEL
  --space SPACE
  --request-id REQUEST_ID
  --text TEXT
";
const SWEEP_USAGE: &str = "usage: secondary-guard.py sweep [-h]\n";
const SWEEP_HELP: &str = "usage: secondary-guard.py sweep [-h]

options:
  -h, --help  show this help message and exit
";

const fn sub(
    name: &'static str,
    opts: &'static [Opt],
    usage: &'static str,
    help: &'static str,
) -> Sub {
    Sub {
        name,
        opts,
        pos: &[],
        usage,
        help,
    }
}

const SUBS: [Sub; 5] = [
    sub("pre-tool", &[HELP, val("--role")], PRE_USAGE, PRE_HELP),
    sub("prompt", &[HELP], PROMPT_USAGE, PROMPT_HELP),
    sub(
        "reply-check",
        &[HELP, val("--user")],
        REPLY_USAGE,
        REPLY_HELP,
    ),
    sub(
        "begin",
        &[
            HELP,
            val("--user"),
            val("--channel"),
            val("--space"),
            val("--request-id"),
            val("--text"),
        ],
        BEGIN_USAGE,
        BEGIN_HELP,
    ),
    sub("sweep", &[HELP], SWEEP_USAGE, SWEEP_HELP),
];

const CLI: Cli = Cli {
    prog: PROG,
    usage: TOP_USAGE,
    help: TOP_HELP,
    top: &[HELP],
    dest: "cmd",
    names: &NAMES,
    required: true,
    subs: &SUBS,
};

fn required(cmd: usize) -> &'static [usize] {
    match cmd {
        2 => &[1],
        3 => &[1, 2, 3, 4, 5],
        _ => &[],
    }
}

fn check(cmd: usize, opt: usize, v: &str) -> Result<(), String> {
    const ROLES: [&str; 2] = ["architect", "pm"];
    match (cmd, opt) {
        (0, 1) if !ROLES.contains(&v) => Err(crate::argparse::invalid_choice("--role", v, &ROLES)),
        _ => Ok(()),
    }
}

fn value(a: &Args, i: usize) -> String {
    a.values.get(i).cloned().flatten().unwrap_or_default()
}

/// `str` as `pathlib.Path(str)` prints it: repeated and trailing `/` and
/// `.` segments dropped, a leading `//` kept.
fn pathlib(s: &str) -> PathBuf {
    let lead = if s.starts_with("//") && !s.starts_with("///") {
        "//"
    } else if s.starts_with('/') {
        "/"
    } else {
        ""
    };
    let parts: Vec<&str> = s
        .split('/')
        .filter(|p| !p.is_empty() && *p != ".")
        .collect();
    let joined = format!("{lead}{}", parts.join("/"));
    PathBuf::from(if joined.is_empty() {
        "."
    } else {
        joined.as_str()
    })
}

/// `users_dir()`: `None` when neither the variable nor a checkout names one.
fn users_dir(opts: &Options) -> Option<PathBuf> {
    match opts.env("SECONDARY_USERS_DIR") {
        Some(v) => Some(pathlib(v)),
        None => opts
            .checkout
            .as_ref()
            .map(|c| c.join("local").join("users")),
    }
}

/// `_now()`.
fn now(opts: &Options) -> Result<Stamp, PyErr> {
    opts.env("SECONDARY_GUARD_NOW")
        .map_or_else(|| Ok(Stamp::now_utc()), parse_ts)
}

fn traceback(e: &PyErr) -> Outcome {
    outcome(String::new(), format!("{}: {}\n", e.class, e.text), 1)
}

/// `{"hookSpecificOutput": {"hookEventName": event, key: text}}` and a newline.
// #12599: shared with the routed hooks (`hooks::route`) for `context` rules.
pub(crate) fn hook_json(event: &str, key: &str, text: &str) -> String {
    hook_doc(event, vec![(key, text)])
}

fn hook_doc(event: &str, fields: Vec<(&str, &str)>) -> String {
    let mut inner = vec![("hookEventName".into(), PyValue::Str(event.into()))];
    inner.extend(
        fields
            .into_iter()
            .map(|(k, v)| (k.into(), PyValue::Str(v.into()))),
    );
    let mut doc = dumps(
        &PyValue::Dict(vec![("hookSpecificOutput".into(), PyValue::Dict(inner))]),
        None,
        true,
    );
    doc.push('\n');
    doc
}

fn deny_json(reason: &str) -> String {
    pre_tool_decision("deny", &format!("secondary-guard: {reason}"))
}

/// The PreToolUse `permissionDecision` document and a newline.
// #12599: shared with the routed hooks (`hooks::route`), so a data-rule deny
// has the guard's shape byte for byte.
pub(crate) fn pre_tool_decision(decision: &str, reason: &str) -> String {
    hook_doc(
        "PreToolUse",
        vec![
            ("permissionDecision", decision),
            ("permissionDecisionReason", reason),
        ],
    )
}

/// Why: `main()` of the scripts; one body for the binary and the parity tests.
/// What: as the module doc says.
/// Test: `secondary_cli_matches_python_goldens`.
pub fn run(args: &[String], stdin: ReadStdin<'_>, opts: &Options) -> Outcome {
    run_within(args, stdin, opts, None)
}

/// [`run`] with `pre-tool`'s wait capped at `cap` when given: the routed
/// hooks' remaining process budget (#12599).
pub fn run_within(
    args: &[String],
    stdin: ReadStdin<'_>,
    opts: &Options,
    cap: Option<Duration>,
) -> Outcome {
    if args.first().map(String::as_str) == Some("pre-tool") {
        let budget = cap.map_or(limit(opts), |c| c.min(limit(opts)));
        return wrapped_pre_tool(args, stdin, opts, budget);
    }
    let (index, a) = match argparse_sub::parse_top_required(&CLI, args, &check, &required).0 {
        Cmd::Run(i, a) => (i, a),
        Cmd::Help(text) => return outcome(text.to_owned(), String::new(), 0),
        Cmd::Error(m) => return outcome(String::new(), m, 2),
        Cmd::None => return outcome(String::new(), String::new(), 0),
    };
    if index == 1 {
        return prompt(opts);
    }
    let Some(d) = users_dir(opts) else {
        if index == 2 {
            // #12286: the held reply names the missing setting.
            return outcome(
                String::new(),
                format!("{PROG}: reply held: {NO_USERS_DIR}\n"),
                1,
            );
        }
        return no_checkout(PROG, "; set SECONDARY_USERS_DIR");
    };
    match index {
        2 => reply(&d, &value(&a, 1), stdin, opts),
        3 => {
            let m = Inbound {
                user: &value(&a, 1),
                channel: &value(&a, 2),
                space: &value(&a, 3),
                request_id: &value(&a, 4),
                text: &value(&a, 5),
            };
            match now(opts).and_then(|t| begin(&d, &m, t)) {
                Ok(()) => outcome(String::new(), String::new(), 0),
                Err(e) if e.class == "GuardError" => {
                    outcome(String::new(), format!("secondary-guard: {}\n", e.text), 1)
                }
                Err(e) => traceback(&e),
            }
        }
        _ => match now(opts).and_then(|t| sweep(&d, t)) {
            Ok((a, t)) => outcome(
                format!("{{\"audit_removed\": {a}, \"thread_removed\": {t}}}\n"),
                String::new(),
                0,
            ),
            Err(e) => traceback(&e),
        },
    }
}

fn reply(d: &Path, user: &str, stdin: ReadStdin<'_>, opts: &Options) -> Outcome {
    // #12286: the owner profile lives in the checkout; without one the
    // filter cannot run, so the reply is held (exit 1), never passed.
    let Some(profile) = opts
        .checkout
        .as_ref()
        .map(|c| c.join("local").join("user.md"))
    else {
        return no_checkout(PROG, "; reply-check needs the owner profile");
    };
    let text = match stdin()
        .map_err(|e| PyErr::msg("OSError", &e))
        .and_then(|b| fsio::decode(&b))
    {
        Ok(t) => t,
        Err(e) => return traceback(&e),
    };
    match reply_check(d, user, &text, &profile) {
        Ok(why) if why.is_empty() => outcome(String::new(), String::new(), 0),
        Ok(why) => outcome(String::new(), format!("{}\n", why.join("; ")), 1),
        Err(e) => traceback(&e),
    }
}

fn prompt(opts: &Options) -> Outcome {
    // The prompt text is read but unused by `on_prompt`; a prompt hook never blocks.
    let Some(d) = users_dir(opts) else {
        return outcome(
            String::new(),
            no_checkout("secondary-guard prompt", "").stderr,
            0,
        );
    };
    match now(opts).and_then(|t| on_prompt(&d, t)) {
        Ok(ctx) if ctx.is_empty() => outcome(String::new(), String::new(), 0),
        Ok(ctx) => outcome(
            hook_json("UserPromptSubmit", "additionalContext", &ctx),
            String::new(),
            0,
        ),
        Err(e) => outcome(
            String::new(),
            format!("secondary-guard prompt: {}\n", e.repr),
            0,
        ),
    }
}

/// Why: the wrapper must deny, never crash, on any `SECONDARY_GUARD_TIMEOUT`.
/// What: the budget in seconds; an unreadable, negative, non-finite or
/// out-of-range value is no time at all (the wrapper's `sleep` fails and the
/// guard is killed at once), so the call is denied.
/// Test: `pre_tool_denies_on_timeout`, `pre_tool_denies_on_out_of_range_timeout`
pub fn limit(opts: &Options) -> Duration {
    match opts.env("SECONDARY_GUARD_TIMEOUT") {
        None => Duration::from_secs(4),
        // #12286: `from_secs_f64` panics on `1e300` before the deny path;
        // the checked form maps every unrepresentable value to zero.
        Some(v) => v
            .trim()
            .parse::<f64>()
            .ok()
            .and_then(|s| Duration::try_from_secs_f64(s).ok())
            .unwrap_or(Duration::ZERO),
    }
}

/// `secondary-guard.sh pre-tool ...`: the Dc6 pre-check, then the guard
/// under the timeout; anything but a clean exit 0 is the wrapper's deny.
fn wrapped_pre_tool(
    args: &[String],
    stdin: ReadStdin<'_>,
    opts: &Options,
    budget: Duration,
) -> Outcome {
    let Some(d) = users_dir(opts) else {
        return no_users_dir_deny();
    };
    if !d.join("current.json").exists() {
        return outcome(String::new(), String::new(), 0);
    }
    let args = args.to_vec();
    within(stdin, opts, d, budget, move |input, d, o| {
        pre_tool(&args, input, d, o)
    })
}

/// Why: owner ruling D5d (#12286): the routed hook must enforce the `pm`
/// role's rules (SU-3, SU-8, SU-21) as well as the `architect` role's, in
/// one in-process call with no second guard run and no new setting.
/// What: `pre-tool` with both roles over one parsed call, one clock and one
/// audit row: the `architect` role first, then the `pm` role only when the
/// first is inactive (no live request). The `architect` role's allow or
/// deny is final. The wait is `cap` (at most [`limit`]), as in [`run_within`].
/// There is no Dc6 short-circuit: the `pm` rules need no live request, so
/// a malformed call is the SU-20 deny even when none is live. No users
/// directory, unreadable stdin, a fault, a panic or the timeout deny as
/// the wrapper does.
/// Test: `hook_program_denies_ops_agent_and_sendmessage_to_a_secondary_user`,
/// `the_routed_hook_denies_a_malformed_call_with_no_live_request`,
/// `the_architect_reply_stays_allowed_when_the_session_lookup_fails`,
/// `a_hung_or_faulting_guard_denies_through_the_router` (tests/hooks_guard.rs).
pub(crate) fn pre_tool_both_roles(
    stdin: ReadStdin<'_>,
    opts: &Options,
    cap: Option<Duration>,
) -> Outcome {
    let budget = cap.map_or(limit(opts), |c| c.min(limit(opts)));
    let Some(d) = users_dir(opts) else {
        return no_users_dir_deny();
    };
    within(stdin, opts, d, budget, |input, d, o| {
        decide_roles(input, d, o, &[Role::Architect, Role::Pm])
    })
}

/// #12286: no users directory to check; fail closed, the deny reason
/// naming the missing setting, the checkout reason on stderr.
fn no_users_dir_deny() -> Outcome {
    let deny = WRAPPER_DENY.replace("guard failed or timed out", NO_USERS_DIR);
    let why = no_checkout(PROG, "; set SECONDARY_USERS_DIR").stderr;
    outcome(deny, why, 0)
}

/// The wrapper's wait: `run` over stdin on its own thread for at most
/// `budget`; unreadable stdin, a nonzero exit, a panic or the timeout is
/// [`WRAPPER_DENY`].
fn within<F>(stdin: ReadStdin<'_>, opts: &Options, d: PathBuf, budget: Duration, run: F) -> Outcome
where
    F: FnOnce(&[u8], &Path, &Options) -> Outcome + Send + 'static,
{
    let Ok(input) = stdin() else {
        return outcome(WRAPPER_DENY.to_owned(), String::new(), 0);
    };
    let (tx, rx) = mpsc::channel();
    let opts2 = opts.clone();
    std::thread::spawn(move || {
        let _ = tx.send(run(&input, &d, &opts2));
    });
    match rx.recv_timeout(budget) {
        Ok(out) if out.code == 0 => outcome(out.stdout, String::new(), 0),
        // A nonzero exit, a panic (sender dropped) or the timeout.
        _ => outcome(WRAPPER_DENY.to_owned(), String::new(), 0),
    }
}

/// `pre_tool(role)` of the `.py`, after argparse.
fn pre_tool(args: &[String], input: &[u8], d: &Path, opts: &Options) -> Outcome {
    let a = match argparse_sub::parse_top_required(&CLI, args, &check, &required).0 {
        Cmd::Run(_, a) => a,
        Cmd::Help(text) => return outcome(text.to_owned(), String::new(), 0),
        Cmd::Error(m) => return outcome(String::new(), m, 2),
        Cmd::None => return outcome(String::new(), String::new(), 0),
    };
    let role = if value(&a, 1) == "pm" {
        Role::Pm
    } else {
        Role::Architect
    };
    decide_roles(input, d, opts, &[role])
}

/// Why: one decision and one audit row per call, however many roles run
/// (#12286): a call denied by two roles counts once toward a burst, and
/// the Architect's reply to its live requester is not refused by the `pm`
/// role when that role cannot read the session.
/// What: `pre_tool`'s decision over `roles` in order: the first role that
/// is not inactive decides (its allow or deny is final, later roles do not
/// run); when every role is inactive, inactive. Only the deciding role's
/// decision is audited.
/// Test: `the_architect_reply_stays_allowed_when_the_session_lookup_fails`,
/// `a_failed_session_lookup_with_no_live_request_still_denies_su3`.
fn decide_roles(input: &[u8], d: &Path, opts: &Options, roles: &[Role]) -> Outcome {
    let sess = || session::current(opts);
    let run = || -> Result<_, PyErr> {
        let call = loads(&fsio::decode(input)?).map_err(|e| PyErr::json(&e))?;
        if !matches!(call, PyValue::Dict(_)) {
            return Err(PyErr::value("hook input is not an object"));
        }
        let g = Guard {
            dir: d,
            now: now(opts)?,
            session: &sess,
            owner: &opts.owner,
        };
        // #12286: the first engaged role decides. The `architect` role's
        // allow exists only under a live request it grants (SU-19), so the
        // `pm` role, and its session lookup, never overrule it.
        let mut chosen: Option<Decision> = None;
        for &role in roles {
            let dec = decide(&call, role, &g)?;
            if dec.decision != "inactive" {
                chosen = Some(dec);
                break;
            }
        }
        let dec = chosen.unwrap_or_else(Decision::inactive);
        // An unwritable audit log raises and denies.
        audit(d, &dec, &call_text(&call), g.now)?;
        Ok(dec)
    };
    let out = match run() {
        Err(e) => deny_json(&format!("fault, denied ({}: {})", e.class, e.text)),
        Ok(dec) if dec.decision == "deny" => deny_json(&format!("{} {}", dec.rule, dec.reason)),
        Ok(_) => String::new(),
    };
    outcome(out, String::new(), 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(dir: &Path, extra: &[(&str, &str)]) -> Options {
        let mut environ = vec![(
            "SECONDARY_USERS_DIR".to_owned(),
            dir.to_string_lossy().into_owned(),
        )];
        environ.extend(
            extra
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned())),
        );
        Options {
            environ,
            checkout: None,
            owner: "Pat".into(),
        }
    }

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| (*s).to_owned()).collect()
    }

    /// Runs `pre-tool` once per budget with the audit log locked, so the guard
    /// stalls, and asserts each run ends in the wrapper's deny.
    fn assert_budgets_deny(budgets: &[&str]) {
        use std::os::fd::AsRawFd;
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let reg = r#"{"version": 1, "enabled": true, "users": [{"name": "u", "status": "active",
            "channels": [{"kind": "g", "id": "s"}], "sessions": [], "classes": []}]}"#;
        std::fs::write(d.join("registry.json"), reg).unwrap();
        let ctx = r#"{"request_id": "r", "user": "u", "channel": "g", "space": "s",
            "received": "2026-11-30T11:59:00Z", "expires": "2026-11-30T12:14:00Z"}"#;
        std::fs::write(d.join("current.json"), ctx).unwrap();
        // A held lock on the audit log stalls the guard past its budget.
        let held = std::fs::File::create(d.join("audit.jsonl")).unwrap();
        // SAFETY: the fd belongs to `held`, open for the whole test.
        assert_eq!(unsafe { libc::flock(held.as_raw_fd(), libc::LOCK_EX) }, 0);
        let call = br#"{"tool_name": "TodoWrite", "tool_input": {}}"#;
        let mut stdin = || Ok(call.to_vec());
        for &budget in budgets {
            let now = ("SECONDARY_GUARD_NOW", "2026-11-30T12:00:00Z");
            let o = opts(d, &[("SECONDARY_GUARD_TIMEOUT", budget), now]);
            let out = run(&args(&["pre-tool"]), &mut stdin, &o);
            assert_eq!(
                (out.stdout.as_str(), out.code),
                (WRAPPER_DENY, 0),
                "{budget}"
            );
        }
        drop(held);
    }

    #[test]
    fn pre_tool_denies_on_timeout() {
        assert_budgets_deny(&["0.2", "soon"]);
    }

    // #12286: a value `Duration` cannot hold denies instead of panicking.
    #[test]
    fn pre_tool_denies_on_out_of_range_timeout() {
        assert_budgets_deny(&["1e300", "-1", "-1e300", "nan", "inf", "-inf"]);
    }

    #[test]
    fn missing_users_dir_messages_name_the_setting() {
        let o = Options::default();
        let mut stdin = || Ok(b"{}".to_vec());
        let out = run(&args(&["pre-tool", "--role", "pm"]), &mut stdin, &o);
        assert_eq!(
            out.stdout,
            "{\"hookSpecificOutput\":{\"hookEventName\":\"PreToolUse\",\"permissionDecision\":\"deny\",\"permissionDecisionReason\":\"secondary-guard: SU-20 no users directory (set SECONDARY_USERS_DIR), denied\"}}\n"
        );
        assert!(out.stderr.contains("SECONDARY_USERS_DIR"));
        assert_eq!(run(&args(&["sweep"]), &mut stdin, &o).code, 1);
        let held = run(&args(&["reply-check", "--user", "u"]), &mut stdin, &o);
        assert_eq!(
            (held.stderr.as_str(), held.code),
            (
                "secondary-guard.py: reply held: no users directory (set SECONDARY_USERS_DIR)\n",
                1
            )
        );
    }

    #[test]
    fn pathlib_normalises_like_python() {
        assert_eq!(pathlib("a//b/./c/"), PathBuf::from("a/b/c"));
        assert_eq!(pathlib("//x/"), PathBuf::from("//x"));
        assert_eq!(pathlib("///x"), PathBuf::from("/x"));
    }
}
