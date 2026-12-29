//! `trusty-architect-hooks < hook.json`: the one entry for every Architect
//! hook event, routed on `hook_event_name` by data rules (#12599).
//!
//! Why: owner ruling Dpp (2026-12-04): every Architect hook folds into one
//! Rust process with its rules as data. PR 1 of 5 adds the router beside the
//! named verbs; the hook config still names the verbs and the scripts (the
//! Architect makes that flip). PR 2 folds in the secondary guard; PR 3 the
//! datg SessionStart arm (`datg_start`, [`super::datg_start`]).
//! What: [`run`] loads the rules ([`rules::load`]), reads the payload's event
//! (PreToolUse, PostToolUse, UserPromptSubmit, SessionStart or Stop) and
//! evaluates it ([`rules::eval::evaluate`]). A deny prints the event's deny
//! document and nothing else runs. Otherwise the allow, the context rules
//! and each `run` built-in (through [`cli::outcome`], the verbs' own code
//! path, or the guard's own code, both its roles on PreToolUse per #12286)
//! print, merged into one
//! JSON document when more than one does. Exit is always 0; every error is
//! a stderr line. A built-in error under a `fail_closed` rule denies, and a
//! built-in's own PreToolUse deny is printed alone, over any allow. Input
//! that cannot be routed (unreadable, not a JSON object, no routed event)
//! still meets a `fail_closed` guard, and the guard and a guarded session
//! lookup share one deadline taken at process start. PR 5: the built-ins
//! write where the scripts write unless `ARCHITECT_HOOKS_WRITES=shadow`
//! ([`super::live_writes::router_writes`]).
//! Test: `tests/hooks_rules.rs`, `tests/hooks_guard.rs`, `tests/hooks_live_writes.rs`.

use std::time::{Duration, Instant};

use serde_json::{Map, Value};

use super::cli::{self, Printed};
use super::datg_start::{self, Context};
use super::live_writes::{Writes, router_writes};
use super::rules::eval::{Call, evaluate};
use super::rules::{self, Action, Builtin, Event, OnError, RuleSet};
use super::{HookError, Outcome};
use crate::secondary::cli::{self as guard, Options, hook_json, pre_tool_decision};
use crate::secondary::sender;
use crate::tmux::{PaneId, Tmux};

/// What [`run`] reads besides stdin.
pub struct Deps<'a> {
    /// What the named verbs read; `run` rules use it unchanged.
    pub hooks: &'a cli::Deps<'a>,
    /// The tmux session name, asked for only by a `session_name` predicate;
    /// `Some(cap)` bounds the lookup (#12599: the guard's remaining budget).
    pub session: &'a dyn Fn(Option<Duration>) -> Option<String>,
    /// #12599 PR 2: what the `secondary_guard` built-in reads.
    pub guard: &'a Options,
    /// #12599: when the process started; the guard's deadline is this plus
    /// its limit (`SECONDARY_GUARD_TIMEOUT`, default 4 s).
    pub started: Instant,
}

/// Why: the binary's no-verb mode (module doc).
/// What: [`run_with`] over the loaded rules; a rule-file error is the first
/// stderr line. Unreadable stdin (`Err`) meets the guard as [`unrouted`] input.
/// Test: `no_subcommand_stdin_routing_denies_ask_user_question`,
/// `a_malformed_override_keeps_the_embedded_deny_with_a_stderr_line`,
/// `unroutable_input_meets_the_guard_like_the_standalone_binary`.
pub fn run(stdin: Result<&[u8], &str>, deps: &Deps) -> Printed {
    let (set, warn) = rules::load(deps.hooks.checkout);
    let mut out = match stdin {
        Ok(bytes) => run_with(bytes, &set, deps),
        Err(e) => unrouted(Err(e), format!("cannot read stdin: {e}"), &set, deps),
    };
    if let Some(w) = warn {
        out.stderr.insert_str(0, &format!("{w}\n"));
    }
    out
}

fn failed(why: String) -> Printed {
    Printed {
        stdout: String::new(),
        stderr: format!("trusty-architect-hooks: {why}\n"),
    }
}

/// The deny document for `event`: PreToolUse's `permissionDecision`, else
/// `{"decision": "block", "reason": ...}`.
fn deny_doc(event: Event, reason: &str) -> String {
    if event == Event::PreToolUse {
        return pre_tool_decision("deny", reason);
    }
    let mut m = Map::new();
    m.insert("decision".into(), Value::from("block"));
    m.insert("reason".into(), Value::from(reason));
    format!("{}\n", Value::Object(m))
}

/// Why: the router once the rules are known; the test seam.
/// What: see the module doc.
/// Test: `tests/hooks_rules.rs`, `merge_folds_documents_into_one`.
pub fn run_with(stdin: &[u8], set: &RuleSet, deps: &Deps) -> Printed {
    let fail = |why: String| unrouted(Ok(stdin), why, set, deps);
    let payload: Value = match serde_json::from_slice(stdin) {
        Ok(v @ Value::Object(_)) => v,
        Ok(_) => return fail("hook input is not a JSON object".to_owned()),
        Err(e) => return fail(format!("hook input is not JSON: {e}")),
    };
    let name = payload.get("hook_event_name").and_then(Value::as_str);
    let Some(event) = name.and_then(Event::parse) else {
        return fail(format!("no routed hook_event_name: {name:?}"));
    };
    let call = Call::new(&payload, event);
    // #12599: with a fail_closed built-in on this event, the session lookup
    // spends only the guard's remaining budget, and none once it is gone
    // (the session rules then follow their own on_error).
    let closed = set
        .rules
        .iter()
        .any(|r| r.event == event && r.action == Action::Run && r.on_error == OnError::FailClosed);
    let session = || {
        if !closed {
            return (deps.session)(None);
        }
        let left = remaining(deps);
        (!left.is_zero())
            .then(|| (deps.session)(Some(left)))
            .flatten()
    };
    let v = evaluate(set, &call, &session);
    let mut stderr: String = v.notes.iter().map(|n| format!("{n}\n")).collect();
    // #12599 PR 5: live writes unless a test or parity run asks for the shadow.
    let (writes, warn) = router_writes(deps.hooks.env);
    if let Some(w) = warn {
        stderr.push_str(&format!("{w}\n"));
    }
    if let Some(r) = v.deny {
        return Printed {
            stdout: deny_doc(event, &r.message),
            stderr,
        };
    }
    let mut docs = Vec::new();
    if let Some(r) = v.allow {
        docs.push(pre_tool_decision("allow", &r.message));
    }
    for r in &v.context {
        docs.push(hook_json(event.name(), "additionalContext", &r.message));
    }
    for r in &v.run {
        let Some(b) = r.run else {
            continue;
        };
        let (printed, error) = builtin(b, event, stdin, deps, writes);
        stderr.push_str(&printed.stderr);
        if let (Some(e), OnError::FailClosed) = (error, r.on_error) {
            let reason = format!("{}: {e}", r.message);
            return Printed {
                stdout: deny_doc(event, &reason),
                stderr,
            };
        }
        // #12599 PR 2: the guard's deny must beat a data allow; Claude Code
        // reads one document, so it is printed alone.
        if event == Event::PreToolUse && denies(&printed.stdout) {
            return Printed {
                stdout: printed.stdout,
                stderr,
            };
        }
        if !printed.stdout.is_empty() {
            docs.push(printed.stdout);
        }
    }
    let (stdout, notes) = merge(docs);
    stderr.extend(notes.iter().map(|n| format!("{n}\n")));
    Printed { stdout, stderr }
}

/// Why: #12599 fail-closed criterion: input the router cannot route must
/// not slip past a fail-closed guard.
/// What: the stderr line `why`; then, when `set` holds a `fail_closed`
/// PreToolUse `secondary_guard` rule, the guard's `pre-tool` over the raw
/// input, as the standalone guard runs it: no live context allows, a live
/// one denies (the SU-20 fault deny for a malformed call, the wrapper deny
/// for unreadable stdin). A guard error denies with the rule's message.
/// A marked prompt is blocked, whatever the guard answers (#13886).
/// Test: `unroutable_input_meets_the_guard_like_the_standalone_binary`,
/// `an_unreadable_marked_prompt_is_blocked`.
fn unrouted(stdin: Result<&[u8], &str>, why: String, set: &RuleSet, deps: &Deps) -> Printed {
    let mut out = failed(why);
    let Some(r) = set.rules.iter().find(|r| {
        r.event == Event::PreToolUse
            && r.run == Some(Builtin::SecondaryGuard)
            && r.on_error == OnError::FailClosed
    }) else {
        return out;
    };
    let (printed, error) = run_guard(Event::PreToolUse, stdin, deps);
    out.stderr.push_str(&printed.stderr);
    out.stdout = match error {
        Some(e) => deny_doc(Event::PreToolUse, &format!("{}: {e}", r.message)),
        None => printed.stdout,
    };
    // #13886: the prompt hook did not run. A PreToolUse deny, printed when
    // limits are live, does not stop a prompt, so the block replaces it.
    let prompt = |raw: &[u8]| marked_prompt(raw) && (out.stdout.is_empty() || is_prompt_event(raw));
    if stdin.is_ok_and(prompt) {
        out.stdout = deny_doc(
            Event::UserPromptSubmit,
            "secondary-guard: a secondary user's prompt is blocked: the hook input cannot be read",
        );
    }
    out
}

/// Whether input that is no routable JSON names the prompt event and holds the
/// secondary user's marker.
fn marked_prompt(raw: &[u8]) -> bool {
    let event = Event::UserPromptSubmit.name().as_bytes();
    sender::marked_raw(raw) && raw.windows(event.len()).any(|w| w == event)
}

/// Whether the `hook_event_name` key of unreadable input says it is a prompt.
/// Input that also names PreToolUse there is a tool call, whose deny stays. A
/// key quoted inside a string has a backslash before its last quote and does
/// not count.
fn is_prompt_event(raw: &[u8]) -> bool {
    const KEY: &[u8] = br#""hook_event_name""#;
    let names = |event: Event| {
        let want = format!("\"{}\"", event.name());
        raw.windows(KEY.len()).enumerate().any(|(i, w)| {
            w == KEY
                && raw[i + KEY.len()..]
                    .trim_ascii_start()
                    .strip_prefix(b":")
                    .is_some_and(|v| v.trim_ascii_start().starts_with(want.as_bytes()))
        })
    };
    names(Event::UserPromptSubmit) && !names(Event::PreToolUse)
}

/// The guard's budget left: its limit less the time since the process started.
fn remaining(deps: &Deps) -> Duration {
    guard::limit(deps.guard).saturating_sub(deps.started.elapsed())
}

/// Why: one call site for every built-in a `run` rule names.
/// What: a `hooks::cli` verb's printed outcome and its swallowed error. The
/// secondary guard (#12599 PR 2) runs, on PreToolUse, both its roles in one
/// in-process call (#12286, owner ruling D5d:
/// [`guard::pre_tool_both_roles`]; the `architect` role decides when it is
/// engaged, the `pm` role when it is inactive), else its `prompt` command
/// line (load-time `check` allows no other event). The guard keeps its
/// fail-closed wrapper; its wait is the process deadline's remainder
/// ([`remaining`], at most `SECONDARY_GUARD_TIMEOUT`, default 4 s): a
/// fault, a panic or a timeout is its own SU-20 deny on stdout, and it
/// exits 0; a nonzero exit is still reported as an error, so a
/// `fail_closed` rule denies. `datg_start` (#12599 PR 3) runs
/// [`super::datg_start::run`] with the owner name the Architect config
/// gives; no checkout is its error. `turn_record` (#12599) appends the
/// per-turn line ([`super::turn_record::run`]) where `writes` says.
/// Test: `secondary_guard_runs_on_routed_pre_tool`,
/// `a_routed_stop_appends_the_turn_record_line`,
/// `hook_program_denies_ops_agent_and_sendmessage_to_a_secondary_user`,
/// `the_routed_session_start_runs_datg_start_in_tm_architect_only`,
/// `a_hung_or_faulting_guard_denies_through_the_router`,
/// `a_hung_tmux_lookup_still_denies_within_the_guard_deadline`.
fn builtin(
    b: Builtin,
    event: Event,
    stdin: &[u8],
    deps: &Deps,
    writes: Writes,
) -> (Printed, Option<String>) {
    let (name, out) = match (b.hook(), b) {
        (Some(hook), _) => (hook, cli::outcome(hook, stdin, deps.hooks, writes)),
        // #12599 PR 3: the datg SessionStart port.
        (None, Builtin::DatgStart) => ("datg-start", datg_start(stdin, deps.hooks)),
        // #12599: AC1, the turn record moves off the `python3 scripts/turn_record.py` Stop entry.
        (None, Builtin::TurnRecord) => ("turn-record", cli::record_turn(stdin, deps.hooks, writes)),
        // #12286 (D5d): routed PreToolUse runs both guard roles in one call.
        (None, Builtin::SecondaryGuard) if event == Event::PreToolUse => {
            let mut read = || Ok::<_, String>(stdin.to_vec());
            let cap = Some(remaining(deps));
            return guard_printed(guard::pre_tool_both_roles(&mut read, deps.guard, cap));
        }
        (None, _) => return run_guard(event, Ok(stdin), deps),
    };
    let error = out.error.as_ref().map(ToString::to_string);
    (cli::print(name, out), error)
}

/// The `datg_start` built-in's outcome: no checkout is its error.
fn datg_start(stdin: &[u8], d: &cli::Deps) -> Outcome {
    let Some(checkout) = d.checkout else {
        return Outcome::from_result(Err(HookError::NoCheckout(d.cwd.to_path_buf())));
    };
    let (owner_name, warn) = cli::owner(checkout, d.env);
    let cx = Context {
        env: d.env,
        checkout,
        now: d.clock.now_unix(),
        pane_session: d.pane_session,
        owner_name: &owner_name,
    };
    let mut out = datg_start::run(stdin, &cx);
    out.warning = match (warn, out.warning) {
        (Some(a), Some(b)) => Some(format!("{a}\n{b}")),
        (a, b) => a.or(b),
    };
    out
}

/// The guard's command line for `event` over `stdin`: `pre-tool --role
/// architect` (the standalone entry, for [`unrouted`] input) or `prompt`.
fn run_guard(event: Event, stdin: Result<&[u8], &str>, deps: &Deps) -> (Printed, Option<String>) {
    let args: &[&str] = if event == Event::PreToolUse {
        &["pre-tool", "--role", "architect"]
    } else {
        &["prompt"]
    };
    let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
    let mut read = || stdin.map(<[u8]>::to_vec).map_err(str::to_owned);
    let out = guard::run_within(&args, &mut read, deps.guard, Some(remaining(deps)));
    guard_printed(out)
}

/// The guard's outcome as printed streams; a nonzero exit is the error.
fn guard_printed(out: crate::writers::Outcome) -> (Printed, Option<String>) {
    let error = (out.code != 0).then(|| format!("secondary-guard exited {}", out.code));
    let printed = Printed {
        stdout: out.stdout,
        stderr: out.stderr,
    };
    (printed, error)
}

/// Whether `doc` is a PreToolUse document whose `permissionDecision` is `deny`.
fn denies(doc: &str) -> bool {
    serde_json::from_str::<Value>(doc)
        .is_ok_and(|v| v["hookSpecificOutput"]["permissionDecision"].as_str() == Some("deny"))
}

/// Why: Claude Code reads one JSON document per hook command, and one
/// event can now run several hooks (Stop runs two).
/// What: none is `""`; one is its bytes unchanged; more are folded into one
/// object: `reason`s and `additionalContext`s joined by newlines in rule
/// order, every other key first-wins. A document that is not a JSON object
/// is dropped with a note.
/// Test: `merge_folds_documents_into_one`,
/// `every_event_prints_its_entries_as_one_document` (tests/hooks_route_parity.rs).
pub(crate) fn merge(docs: Vec<String>) -> (String, Vec<String>) {
    if docs.len() < 2 {
        return (docs.into_iter().next().unwrap_or_default(), Vec::new());
    }
    let (mut top, mut inner) = (Map::new(), Map::new());
    let (mut reasons, mut context, mut notes) = (Vec::new(), Vec::new(), Vec::new());
    for doc in docs {
        let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&doc) else {
            notes.push(format!(
                "hooks: dropped an output that is not a JSON object: {doc:?}"
            ));
            continue;
        };
        for (k, v) in obj {
            match v {
                Value::String(s) if k == "reason" => reasons.push(s),
                Value::Object(h) if k == "hookSpecificOutput" => {
                    for (hk, hv) in h {
                        match hv {
                            Value::String(s) if hk == "additionalContext" => context.push(s),
                            hv => {
                                inner.entry(hk).or_insert(hv);
                            }
                        }
                    }
                }
                v => {
                    top.entry(k).or_insert(v);
                }
            }
        }
    }
    // #12599 PR 5: Claude Code feeds back every blocking Stop hook's reason,
    // so all are kept; the embedded rules put ilio-stop before the footer
    // check, so the IL-REJECT line comes first.
    if !reasons.is_empty() {
        top.insert("reason".into(), Value::from(reasons.join("\n")));
    }
    if !context.is_empty() {
        inner.insert("additionalContext".into(), Value::from(context.join("\n")));
    }
    if !inner.is_empty() {
        top.insert("hookSpecificOutput".into(), Value::Object(inner));
    }
    (format!("{}\n", Value::Object(top)), notes)
}

/// Why: a `session_name` predicate needs the session when the payload has
/// none; Claude Code runs the hook inside the session's pane.
/// What: `None` unless `$TMUX` is set; then the session of `$TMUX_PANE`
/// (`display-message -p -t <pane> '#S'`), or of the current client when no
/// pane is set. A `$TMUX_PANE` that is not a `%N` id, an empty answer or a
/// tmux error is `None`.
/// Test: `the_tmux_session_is_read_only_inside_tmux`.
pub fn tmux_session(env: &dyn Fn(&str) -> Option<String>, tmux: &dyn Tmux) -> Option<String> {
    env("TMUX").filter(|t| !t.is_empty())?;
    // #8443: only an immutable `%N` id is an exact `-t` target.
    let pane = env("TMUX_PANE")
        .filter(|p| !p.is_empty())
        .map(|p| PaneId::parse(&p))
        .transpose()
        .ok()?;
    let mut args = vec!["display-message", "-p"];
    if let Some(p) = pane.as_ref() {
        args.extend(["-t", p.as_target()]);
    }
    args.push("#S");
    let name = tmux.run(&args).ok()?.trim().to_owned();
    (!name.is_empty()).then_some(name)
}
