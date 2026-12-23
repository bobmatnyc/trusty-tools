//! The port of `ilio-start.py`: the Architect's SessionStart hook that
//! injects the IL response-model rules, short form (#12291 W3c-1).
//!
//! Why: the IL digest (same event) carries goals, tasks and session by id;
//! this hook adds only the short rules the digest lacks.
//! What: [`run`] reads the hook JSON (empty stdin reads as `{}`); for a
//! SessionStart event (or none named) outside a subagent it prints
//! `{"hookSpecificOutput": {"hookEventName": "SessionStart",
//! "additionalContext": RULES}}` with the ledger project filled in. Any
//! error prints nothing and exits 0 (fail open). Nothing is written.
//! The `ilio-start.sh` wrapper (the tmux session gate) is not part of this
//! port; the cutover slice replaces the wrapper.
//! Test: `ilio_start_matches_python_goldens` (tests/hooks_parity.rs),
//! `tests/hooks_fail_open.rs`.

use std::path::Path;

use crate::hooks::{HookError, Outcome, hook_object, stdin_text};
use crate::pyjson_load::PyValue;
use crate::pyval::{dumps, get, has};

/// `RULES`, with `{proj}` where the ledger project goes.
pub const RULES: &str = concat!(
    "IL response model (skill il-response-model). Ledger {proj} (ids `ar-...`; `python3 scripts/ilio.py table` lists the ids ",
    "and the R replies). A turn that is NOT an owner-facing reply (poll wake, heartbeat, MCP or cross-session message, relay, ",
    "handback) ends with exactly one ```il fenced block and no prose beside it. Required fields: task, done, pct, next ",
    "(order and the other fields: il-response-model). Pipe the block through `python3 scripts/ilio.py apply` (`ilio.py check` ",
    "validates first). A reply to the owner stays prose with the dashboard footer and tally, no il block. No secret values. ",
    "Before a clear: `python3 scripts/ilio.py collapse`; INVARIANT FAILED means do not clear."
);

/// `ilio.project()`: `$ILIO_PROJECT` when set and non-empty, else
/// `<checkout>/local/il`.
pub fn project(env: &dyn Fn(&str) -> Option<String>, checkout: &Path) -> String {
    env("ILIO_PROJECT")
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| {
            checkout
                .join("local")
                .join("il")
                .to_string_lossy()
                .into_owned()
        })
}

/// `build(project)`: [`RULES`] with the project filled in.
pub fn build(project: &str) -> String {
    RULES.replace("{proj}", project)
}

fn decide(
    stdin: &[u8],
    env: &dyn Fn(&str) -> Option<String>,
    checkout: &Path,
) -> Result<Option<String>, HookError> {
    let text = stdin_text(stdin)?;
    let hook = hook_object(if text.is_empty() { "{}" } else { text })?;
    if has(&hook, "agent_id") {
        return Ok(None);
    }
    match get(&hook, "hook_event_name") {
        None | Some(PyValue::Null) => {}
        Some(PyValue::Str(s)) if s == "SessionStart" => {}
        Some(_) => return Ok(None),
    }
    let ctx = build(&project(env, checkout));
    let out = PyValue::Dict(vec![(
        "hookSpecificOutput".into(),
        PyValue::Dict(vec![
            ("hookEventName".into(), PyValue::Str("SessionStart".into())),
            ("additionalContext".into(), PyValue::Str(ctx)),
        ]),
    )]);
    Ok(Some(dumps(&out, None, true)))
}

/// Why: the hook's whole contract is stdout and exit code.
/// What: `main()`: see the module doc. `checkout` is the script's `REPO`.
/// Test: `ilio_start_matches_python_goldens`,
/// `every_error_arm_prints_nothing_and_exits_zero`.
pub fn run(stdin: &[u8], env: &dyn Fn(&str) -> Option<String>, checkout: &Path) -> Outcome {
    Outcome::from_result(decide(stdin, env, checkout))
}
