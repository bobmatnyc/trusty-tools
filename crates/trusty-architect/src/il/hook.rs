//! `datg.py hook`: the Claude Code hook entry (`hook_output`, `run_hook`).
//!
//! Why: AC1 of #12298 has `hook`, `check-dispatch` and `stamp` replay the
//! frozen Python byte for byte before the Stop and SessionStart hooks switch;
//! this is the `hook` part, over [`super::dispatch`] and [`super::stamp`].
//! What: [`run_hook`] parses the hook JSON, resolves the ledger, and returns
//! what [`hook_output`] makes of it as compact JSON, or nothing. SessionStart:
//! the DATG rules, the ledger summary, due reminders and the digest. Stop:
//! [`stamp_turn`] (its warnings go to stderr as `datg: <w>`). PreToolUse on
//! `Agent`/`Task`: [`check_dispatch`]; `block` denies, `warn` logs a
//! `hook_warning` and adds context. Every failure prints nothing (fail open)
//! and is returned in [`HookOut::skipped`]. Source: Architect
//! `scripts/datg.py` 1847-1898 at freeze 78fc1e2888 (#12298: re-frozen from
//! 2b2096bf06; these lines did not change). Unwired:
//! `trusty-architect-il hook` still refuses (Architect ruling (c)).
//!
//! Departures, each marked at its site:
//! - #12897: the ambient task mode is `[pm] task_ref_mode` ([`read_mode`]),
//!   never `$TASK_TAG_MODE` or `local/task-mode`; `read_mode`'s notes go to stderr.
//! - #12298: the Stop hook waits at most [`HookEnv::lock_wait`] for `.lock`
//!   ([`HOOK_LOCK_WAIT`]); the Python's `flock` waits forever. Past the bound
//!   it writes nothing and prints nothing.
//! - #12599: the owner's name in the reminders line is [`HookEnv::owner_name`].
//! - #12298: a missed task token goes to [`HookEnv::on_task_miss`] (the
//!   wiring's choice; #12293 keeps the trial-store writers out of `il`), not
//!   straight to the Architect inbox.
//!
//! Test: `hook_golden_replays_against_the_port`, `hook_golden_records_its_source`
//! (`tests/hook_parity.rs`); `hook_reads_the_task_mode_from_the_config`,
//! `a_held_lock_fails_the_stop_hook_open_within_the_bound`,
//! `the_stop_hook_never_writes_under_a_held_python_lock` (`tests/hook_fail_open.rs`).

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::dispatch::{check_dispatch, index, items, str_of, task_problem, top_goal, type_of};
use super::error::IlError;
use super::guards::{PyErr, PyResult};
use super::hook_remind::{digest_raises, footer};
use super::json::{Json, obj};
use super::ledger::Ledger;
use super::ops::Ctx;
use super::stamp::{StampError, log_hook_warning, stamp_turn};
use super::store::{Paths, Where, load_state, per_pm_session_with, resolve_with};
use crate::architect_config::Env;
use crate::clock::Clock;
use crate::hooks::datg_start::RULES;
use crate::pyjson_load::{PyValue, loads};
use crate::pyval::{dumps_compact, from_json, get, to_json, truthy};
use crate::tasks::track::tag_mode::read_mode;

/// The Stop hook's wait for `.lock` (#12298): a held lock costs at most this
/// before the hook gives up, writes nothing and prints nothing.
pub const HOOK_LOCK_WAIT: Duration = Duration::from_millis(500);

/// `build_digest`'s default token budget.
const DIGEST_TOKENS: i64 = 3000;

/// What [`run_hook`] reads besides stdin.
pub struct HookEnv<'a> {
    /// The process environment (`CLAUDE_PROJECT_DIR`, `DATG_*`, `TMUX_PANE`, `HOME`).
    pub env: Env<'a>,
    /// `os.getcwd()`: the project when nothing names one, and the base of a relative one.
    pub cwd: &'a Path,
    /// The Architect checkout: `scripts/datg.py` in the rules line, and `read_mode`'s checkout.
    pub checkout: &'a Path,
    /// Wall time.
    pub clock: &'a dyn Clock,
    /// The tmux session of a pane (`datg._tmux_session`).
    pub pane_session: &'a dyn Fn(&str) -> Option<String>,
    /// The owner's name in the reminders line.
    pub owner_name: &'a str,
    /// How long the Stop hook waits for `.lock`; [`HOOK_LOCK_WAIT`] when wired.
    pub lock_wait: Duration,
    /// A dispatch's missed task token, as `(kind, reason, who)`; never fails.
    pub on_task_miss: &'a dyn Fn(&str, &str, &str),
}

/// What the hook prints, and why it printed nothing when it failed open.
#[derive(Debug, Default)]
pub struct HookOut {
    /// The compact JSON document, or empty (no newline; the caller adds one).
    pub stdout: String,
    /// Newline-ended stderr lines: `read_mode`'s notes, then `datg: <warning>`.
    pub stderr: String,
    /// The failure the hook swallowed, if any.
    pub skipped: Option<HookFault>,
}

/// Why the hook printed nothing.
#[derive(Debug, thiserror::Error)]
pub enum HookFault {
    /// Stdin is not a JSON object, or names its project wrongly.
    #[error("payload: {0}")]
    Payload(String),
    /// The ledger: missing or malformed `state.json`, a held `.lock`, an I/O error.
    #[error("{0}")]
    Ledger(#[from] IlError),
    /// An exception the Python raises on a value of the wrong shape.
    #[error("{0}")]
    Py(#[from] PyErr),
    /// #12298: the bounded Stop hook withdrew its write; nothing was written.
    #[error("abandoned before the write; nothing written")]
    Abandoned,
    /// #12298: the Stop hook's store work outlived its latency budget.
    #[error("no answer from the ledger store within {0:?}; nothing written")]
    Budget(Duration),
    /// #12298: the Stop hook's store work is still writing at the budget's end.
    #[error("the ledger write was still running after {0:?}")]
    Writing(Duration),
    /// #12298: the Stop hook's worker died without an answer.
    #[error("the ledger worker stopped without an answer")]
    Lost,
    /// #12298: the Stop hook could not start its worker.
    #[error("cannot start the ledger worker: {0}")]
    Spawn(String),
}

impl From<StampError> for HookFault {
    fn from(e: StampError) -> Self {
        match e {
            StampError::Il(e) => Self::Ledger(e),
            StampError::Py(e) => Self::Py(e),
            StampError::Abandoned => Self::Abandoned,
        }
    }
}

/// The ledger the hook resolved.
pub struct Site<'a> {
    /// The resolution inputs (for `per_pm_session`).
    pub w: &'a Where,
    /// The ledger, with the hook's lock wait.
    pub ledger: &'a Ledger,
}

fn py_err<T>(kind: &'static str, msg: String) -> PyResult<T> {
    Err(PyErr { kind, msg })
}

/// Why: `summary(st)` raises where the Python indexes a missing key or
/// compares unlike ranks, and `run_hook` then prints nothing.
/// What: `TOP <id> <title[:60]>; OPEN <ids>; ANSWERED <ids>` (five ids each),
/// or the `KeyError`/`TypeError` the Python raises.
/// Test: the `start-*` golden cases (`goal-without-status`, `goal-ranks-mixed`,
/// `title-not-string`, `open-id-not-string`).
fn summary(st: &Json) -> PyResult<String> {
    let goals = items(st, "goals")?;
    let mut any_active = false;
    for g in goals {
        any_active |= index(g, "status")?.as_str() == Some("active");
    }
    let (mut open, mut answered) = (Vec::new(), Vec::new());
    for i in items(st, "items")? {
        match index(i, "status")?.as_str() {
            Some("open") => open.push(index(i, "id")?),
            Some("answered") => answered.push(index(i, "id")?),
            _ => {}
        }
    }
    let mut parts = Vec::new();
    if any_active {
        let g = top_goal(goals)?;
        let title: String = match index(g, "title")? {
            Json::Str(t) => t.chars().take(60).collect(),
            Json::Arr(a) => str_of(&Json::Arr(a.iter().take(60).cloned().collect())),
            other => {
                return py_err(
                    "TypeError",
                    format!("'{}' object is not subscriptable", type_of(other)),
                );
            }
        };
        parts.push(format!("TOP {} {title}", str_of(index(g, "id")?)));
    }
    for (label, ids) in [("OPEN", open), ("ANSWERED", answered)] {
        if ids.is_empty() {
            continue;
        }
        let mut words = Vec::new();
        for (n, id) in ids.iter().take(5).enumerate() {
            match id {
                Json::Str(s) => words.push(s.as_str()),
                other => {
                    return py_err(
                        "TypeError",
                        format!(
                            "sequence item {n}: expected str instance, {} found",
                            type_of(other)
                        ),
                    );
                }
            }
        }
        parts.push(format!("{label} {}", words.join(",")));
    }
    Ok(parts.join("; "))
}

/// `{"hookSpecificOutput": {"hookEventName": event, <pairs>}}`.
fn document(event: &str, pairs: &[(&str, &str)]) -> Json {
    let mut inner = obj([("hookEventName", event.into())]);
    for (k, v) in pairs {
        inner.set(k, *v);
    }
    obj([("hookSpecificOutput", inner)])
}

/// The SessionStart `additionalContext`.
fn session_start(st: &Json, site: &Site<'_>, hx: &HookEnv<'_>) -> Result<String, HookFault> {
    let mut py = hx
        .checkout
        .join("scripts")
        .join("datg.py")
        .to_string_lossy()
        .into_owned();
    let pm = per_pm_session_with(site.w, hx.pane_session)?;
    if let Some(pm) = &pm {
        py.push_str(&format!(" --session {pm}"));
    }
    // `{code}` first, so a checkout path holding `{code}` is not filled twice.
    let text = RULES.replace("{code}", st.s("code")).replace("{py}", &py);
    let s = summary(st)?;
    let now = hx.clock.now_unix();
    // #12298: any raise in the Python's reminders block is `rl = ""` (the line dropped).
    let rl = footer(st, now)
        .filter(|rest| !rest.is_empty())
        .map_or_else(String::new, |rest| {
            // #12599: the owner's name is the caller's, never a literal.
            format!(
                "\nREMINDERS DUE, act on them this turn; {} acks with `ack <id>`: {rest}",
                hx.owner_name
            )
        });
    // `_digest_sections`: `per_pm_session(project) or DATG_SESSION or code`.
    let name = pm
        .or_else(|| (hx.env)("DATG_SESSION").filter(|v| !v.is_empty()))
        .unwrap_or_else(|| st.s("code").to_owned());
    let sep = if s.is_empty() { "" } else { " " };
    // #12298: a raising digest is `dig = rl`: no newline and no digest.
    if digest_raises(st) {
        return Ok(format!("{text}{sep}{s}{rl}"));
    }
    let dig = super::build_digest(&site.ledger.paths, &name, st, DIGEST_TOKENS, now);
    Ok(format!("{text}{sep}{s}{rl}\n{dig}"))
}

/// The PreToolUse decision on an `Agent`/`Task` prompt.
fn pre_tool(
    st: &Json,
    payload: &Json,
    paths: &Paths,
    hx: &HookEnv<'_>,
    ctx: &Ctx<'_>,
    notes: &mut Vec<String>,
) -> Result<Option<Json>, HookFault> {
    let prompt = match payload.get("tool_input").filter(|v| v.truthy()) {
        None => "",
        Some(ti @ Json::Obj(_)) => match ti.get("prompt").filter(|v| v.truthy()) {
            None => "",
            Some(Json::Str(p)) => p.as_str(),
            // `re` raises on a non-str prompt, or `check_dispatch` allows: no output either way.
            Some(other) => {
                return Err(PyErr {
                    kind: "TypeError",
                    msg: format!(
                        "expected string or bytes-like object, got '{}'",
                        type_of(other)
                    ),
                }
                .into());
            }
        },
        Some(other) => {
            let msg = format!("'{}' object has no attribute 'get'", type_of(other));
            return Err(PyErr {
                kind: "AttributeError",
                msg,
            }
            .into());
        }
    };
    // #12298 #12897: the ambient task mode is `[pm] task_ref_mode`, the one
    // source in the Rust tree; the freeze read $TASK_TAG_MODE, then local/task-mode.
    let mode = read_mode(hx.env, hx.checkout);
    notes.extend(mode.notes);
    let now = hx.clock.now_unix();
    let now_us = (now * 1e6).floor() as i64;
    let (dec, msg) = check_dispatch(st, prompt, now_us, mode.mode)?;
    if dec != "allow"
        && let Some(tp) = task_problem(st, prompt)?
    {
        // #12298: the caller owns where a missed token goes (#12293: the trial
        // store, which `il` may not reach), not the Architect inbox.
        (hx.on_task_miss)("dispatch", &tp, &ctx.env_session);
    }
    Ok(match dec {
        "block" => Some(document(
            "PreToolUse",
            &[
                ("permissionDecision", "deny"),
                ("permissionDecisionReason", &msg),
            ],
        )),
        "warn" => {
            // #12298: the slice-2 port of `log_hook_warning`; it swallows a failed append.
            log_hook_warning(paths, ctx, &msg);
            let context = format!("{msg} (warn mode)");
            Some(document("PreToolUse", &[("additionalContext", &context)]))
        }
        _ => None,
    })
}

/// Why: `datg.hook_output`, the per-event decision on a loaded ledger.
/// What: SessionStart gives the rules document; Stop runs [`stamp_turn`] and
/// gives nothing; PreToolUse on `Agent`/`Task` gives a deny or a warn-mode
/// context, or nothing on `allow`; every other event gives nothing. `notes`
/// gets `read_mode`'s stderr lines; `ctx.warnings` gets `stamp_turn`'s.
///
/// # Errors
/// What the Python raises there ([`HookFault`]); [`run_hook`] prints nothing on it.
/// Test: `hook_golden_replays_against_the_port`.
pub fn hook_output(
    event: Option<&str>,
    st: &Json,
    payload: &Json,
    site: &Site<'_>,
    hx: &HookEnv<'_>,
    ctx: &mut Ctx<'_>,
    notes: &mut Vec<String>,
) -> Result<Option<Json>, HookFault> {
    match event {
        Some("SessionStart") => {
            let context = session_start(st, site, hx)?;
            Ok(Some(document(
                "SessionStart",
                &[("additionalContext", &context)],
            )))
        }
        Some("Stop") => {
            // #12298: the slice-2 port; `site.ledger` carries the bounded lock wait.
            stamp_turn(site.ledger, payload, ctx)?;
            Ok(None)
        }
        Some("PreToolUse")
            if matches!(
                payload.get("tool_name").and_then(Json::as_str),
                Some("Agent" | "Task")
            ) =>
        {
            pre_tool(st, payload, &site.ledger.paths, hx, ctx, notes)
        }
        _ => Ok(None),
    }
}

/// `run_hook`'s parse: the payload as a dict, or `None` for a subagent's (truthy `agent_id`).
pub(super) fn parse_payload(stdin: &str) -> Result<Option<PyValue>, HookFault> {
    let text = if stdin.is_empty() { "{}" } else { stdin };
    let payload = loads(text).map_err(|e| HookFault::Payload(e.msg))?;
    if !matches!(payload, PyValue::Dict(_)) {
        return Err(HookFault::Payload("not an object".into()));
    }
    if get(&payload, "agent_id").is_some_and(truthy) {
        return Ok(None);
    }
    Ok(Some(payload))
}

/// The resolution inputs a payload names (no I/O): `$CLAUDE_PROJECT_DIR`, else
/// `cwd`, else [`HookEnv::cwd`], and the `$DATG_*` and `$TMUX_PANE` variables.
pub(super) fn where_of(payload: &PyValue, hx: &HookEnv<'_>) -> Result<Where, HookFault> {
    let var = |k: &str| (hx.env)(k).filter(|v| !v.is_empty());
    let project = match (
        var("CLAUDE_PROJECT_DIR"),
        get(payload, "cwd").filter(|v| truthy(v)),
    ) {
        (Some(p), _) => PathBuf::from(p),
        (None, Some(PyValue::Str(c))) => PathBuf::from(c),
        (None, Some(_)) => return Err(HookFault::Payload("cwd is not a string".into())),
        (None, None) => hx.cwd.to_path_buf(),
    };
    Ok(Where {
        project: hx.cwd.join(project),
        session: None,
        state_dir: var("DATG_STATE_DIR").map(|d| hx.cwd.join(d)),
        env_session: var("DATG_SESSION"),
        tmux_pane: var("TMUX_PANE"),
    })
}

/// The ledger a payload names, as `run_hook` resolves it, with the hook's lock wait.
fn resolve_site(payload: &PyValue, hx: &HookEnv<'_>) -> Result<(Where, Ledger), HookFault> {
    let w = where_of(payload, hx)?;
    let ledger = Ledger {
        wait: hx.lock_wait,
        ..Ledger::new(resolve_with(&w, hx.pane_session)?)
    };
    Ok((w, ledger))
}

fn decide(
    stdin: &str,
    hx: &HookEnv<'_>,
    ctx: &mut Ctx<'_>,
    notes: &mut Vec<String>,
) -> Result<Option<Json>, HookFault> {
    let Some(payload) = parse_payload(stdin)? else {
        return Ok(None);
    };
    let (w, ledger) = resolve_site(&payload, hx)?;
    let st = load_state(&ledger.paths)?;
    let payload = to_json(&payload);
    let event = payload.get("hook_event_name").and_then(Json::as_str);
    let site = Site {
        w: &w,
        ledger: &ledger,
    };
    hook_output(event, &st, &payload, &site, hx, ctx, notes)
}

/// Why: `datg.run_hook`, the hook's whole contract: stdout, stderr, exit 0.
/// What: parses `stdin` (`{}` when empty) as Python's `json.loads` does; a
/// non-object or a truthy `agent_id` prints nothing. The project is
/// `$CLAUDE_PROJECT_DIR`, else the payload's `cwd`, else [`HookEnv::cwd`]; the
/// ledger resolves as `datg_dir` does (`$DATG_STATE_DIR`, `$DATG_SESSION`,
/// `$TMUX_PANE`). Any failure is no stdout and the fault in `skipped`.
/// Test: `hook_golden_replays_against_the_port`,
/// `a_held_lock_fails_the_stop_hook_open_within_the_bound`,
/// `malformed_input_prints_nothing`.
pub fn run_hook(stdin: &str, hx: &HookEnv<'_>) -> HookOut {
    let mut ctx = Ctx {
        clock: hx.clock,
        env_session: (hx.env)("DATG_SESSION").unwrap_or_default(),
        warnings: Vec::new(),
    };
    let mut notes = Vec::new();
    let result = decide(stdin, hx, &mut ctx, &mut notes);
    let mut out = HookOut::default();
    for n in notes {
        out.stderr.push_str(&n);
        out.stderr.push('\n');
    }
    for w in &ctx.warnings {
        out.stderr.push_str(&format!("datg: {w}\n"));
    }
    match result {
        Ok(Some(doc)) => out.stdout = dumps_compact(&from_json(&doc)),
        Ok(None) => {}
        Err(e) => out.skipped = Some(e),
    }
    out
}
