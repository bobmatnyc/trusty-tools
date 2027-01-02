//! `build_output` and `main` of `pending_hook_dedupe.py` (#12291 W3c-2): the
//! context text the PostToolUse / UserPromptSubmit hook injects.
//!
//! Why: one hook carries every per-turn line the Architect needs (user state,
//! pending owner answers, technical level, unread PM messages, names, unfiled
//! instructions, reminders, stalled tasks); each line has its own guard, so a
//! failing source says so instead of blocking the call.
//! What: [`build_output`] runs the script's steps in order over a
//! [`Sources`] the caller supplies, through the throttles of
//! [`crate::hooks::pending_dedupe`], and returns the `hookSpecificOutput`
//! JSON plus the lines the script writes to stderr. [`run`] is `main`.
//!
//! Departures, each marked `// #12291:` at its site:
//! - the sibling modules (`owner_answers`, `user_state`, `pm_cursor`,
//!   `aliases`, `instructions_intake`, `il_remind`, `stalled_tasks`,
//!   `model_cases`) are the [`Sources`] trait: wiring the Rust ports behind it
//!   is the cutover slice, and an owner-signal write, a reminder ack and the
//!   model-case tick are the caller's (no-ops until then);
//! - the state file is the path the caller passes (a shadow until the switch);
//! - the reminders line names the configured owner, `the owner` when unset,
//!   where the script carries the owner's name as a literal.
//!
//! #13875: a prompt that reads as the owner's while the secondary guard has a
//! request staged ([`run_guarded`]) gets none of the owner's steps.
//!
//! Test: `pending_build_output_matches_python_goldens` (tests/hooks_w3c2_parity.rs),
//! `pending_output_error_arms` (tests/hooks_fail_open.rs).

use std::path::Path;

use crate::hooks::pending_dedupe::{
    REMIND_SECS, decide, entry, level_line, load, owner_prompt, pop, save, set, throttle,
    turn_speaker,
};
use crate::hooks::py::{PyErr, py_float};
use crate::hooks::{HookError, Outcome};
use crate::pyjson_load::{PyValue, loads};
use crate::pystr::strip;
use crate::pyval::{dumps, get, has, is_str, py_str, truthy};
use crate::secondary::sender::GUARDED_LINE;

/// What `build_output` reads, one method per sibling-module call.
///
/// Every method returns the exception the Python call would raise as a
/// [`PyErr`]; `build_output` applies the script's guard to it.
pub trait Sources {
    /// `user_state.record_signal(qroot, "turn in tm-architect", now)` (a write).
    fn record_signal(&self, now: f64) -> Result<(), PyErr>;
    /// `user_state.sync_signal(qroot, now)` (a write).
    fn sync_signal(&self, now: f64) -> Result<(), PyErr>;
    /// `owner_answers.qualified(qroot, owner_answers.pending(qroot))`, as a JSON list.
    fn pending(&self) -> Result<String, PyErr>;
    /// `user_state.effective(qroot, now)`: `(state, reason)`, `""` for falsy.
    fn effective(&self, now: f64) -> Result<(String, String), PyErr>;
    /// `technical_level.read(qroot)`.
    fn level(&self) -> Result<String, PyErr>;
    /// #13855: `technical_level.read_user(name)`: a secondary user's level,
    /// never the owner's.
    fn user_level(&self, name: &str) -> Result<String, PyErr>;
    /// `pm_cursor.inject_block(now=now)`, `""` for none.
    fn inject_block(&self, now: f64) -> Result<String, PyErr>;
    /// `aliases.resolve_line(prompt)`, `""` for none.
    fn resolve_names(&self, prompt: &str) -> Result<String, PyErr>;
    /// `instructions_intake.line(instructions.Ctx())`, `""` for none.
    fn intake(&self) -> Result<String, PyErr>;
    /// #12291: `true` drops the `INSTRUCTIONS INTAKE: check failed` line (the
    /// sources report the failure on stderr themselves); the throttle is skipped either way.
    fn quiet_intake_failure(&self) -> bool {
        false
    }
    /// `os.path.isfile(datg.paths(il_remind.il_dir())[1])`.
    fn remind_ready(&self) -> Result<bool, PyErr>;
    /// `il_remind.ack(project, prompt, clock)` (a write): `(acked, problems)`.
    fn remind_ack(&self, prompt: &str, now: f64) -> Result<(Vec<String>, Vec<String>), PyErr>;
    /// `il_remind.footer_line(rows)` of the unacked rows; `None` when there are none.
    fn remind_footer(&self, now: f64) -> Result<Option<String>, PyErr>;
    /// `stalled_tasks.line(datg.load_state(<checkout>/local/il))`, `""` for none.
    fn stalled_line(&self) -> Result<String, PyErr>;
    /// `stalled_tasks.unasked_line(...)`, `""` for none.
    fn unasked_line(&self) -> Result<String, PyErr>;
    /// `model_cases.tick(now)` (a detached spawn; the caller's no-op until the switch).
    fn tick(&self, now: f64) -> Result<(), PyErr>;
    /// #12294: `queued_in_questions()`: the ids in `inbox/interactive-queue.txt` while
    /// the questions session runs, else none (the default: nothing is parked).
    fn queued_in_questions(&self) -> Result<Vec<String>, PyErr> {
        Ok(Vec::new())
    }
}

/// What `build_output` reads besides the hook input and the sources.
pub struct Context<'a> {
    /// The dedupe state file (#12291: a shadow path until the switch).
    pub state_path: &'a Path,
    /// The clock, epoch seconds.
    pub now: f64,
    /// The owner's name (`owner_name`); `""` reads `the owner`.
    pub owner_name: &'a str,
}

/// What `build_output` produced.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Built {
    /// The JSON line, `None` when there is nothing to say.
    pub stdout: Option<String>,
    /// The lines the script writes to stderr.
    pub stderr: Vec<String>,
}

fn session_of(d: &PyValue) -> String {
    get(d, "session_id").map_or_else(String::new, py_str)
}

fn is_prompt(d: &PyValue) -> bool {
    is_str(get(d, "hook_event_name"), "UserPromptSubmit")
}

/// Why: reminders the owner has not acked must be acted on, and an owner
/// `ack ...` turn is applied first.
/// What: `reminder_lines(d, now)`: nothing without a ledger; on an `owner` turn
/// the ack result lines; then the `REMINDERS DUE` line, every prompt, else on
/// change or every [`REMIND_SECS`]; no rows drops the throttle entry.
/// Test: `pending_build_output_matches_python_goldens` (`remind-*`, `*-everything`).
///
/// # Errors
/// Any source raise, a footer with no `: `, a bad throttle entry.
fn reminder_lines(
    d: &PyValue,
    owner: bool,
    src: &dyn Sources,
    ctx: &Context,
) -> Result<Vec<String>, PyErr> {
    if !src.remind_ready()? {
        return Ok(Vec::new());
    }
    let mut lines = Vec::new();
    if owner {
        let prompt = get(d, "prompt")
            .filter(|v| truthy(v))
            .map_or_else(String::new, py_str);
        let (acked, problems) = src.remind_ack(strip(&prompt), ctx.now)?;
        if !acked.is_empty() {
            lines.push(format!(
                "REMINDERS ACKED by the owner: {}",
                acked.join(", ")
            ));
        }
        if !problems.is_empty() {
            lines.push(format!("REMINDER ACK FAILED: {}", problems.join("; ")));
        }
    }
    let footer = src.remind_footer(ctx.now)?;
    let key = format!("remind:{}", session_of(d));
    let mut state = load(ctx.state_path);
    let raw = state
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, v)| truthy(v));
    let Some(footer) = footer else {
        if raw == Some(true) {
            pop(&mut state, &key);
            save(ctx.state_path, &state);
        }
        return Ok(lines);
    };
    let Some((_, text)) = footer.split_once(": ") else {
        return Err(PyErr::new("IndexError", "list index out of range"));
    };
    let prev = entry(&state, &key)?;
    let changed = || {
        !prev
            .as_ref()
            .is_some_and(|p| p.iter().any(|(k, v)| k == "fp" && is_str(Some(v), text)))
    };
    let due = || -> Result<bool, PyErr> {
        let last = prev
            .as_ref()
            .and_then(|p| p.iter().find(|(k, _)| k == "last"))
            .map_or(Ok(0.0), |(_, v)| py_float(v))?;
        Ok(ctx.now - last >= REMIND_SECS)
    };
    if is_prompt(d) || changed() || due()? {
        let owner = if strip(ctx.owner_name).is_empty() {
            "the owner"
        } else {
            ctx.owner_name
        };
        set(
            &mut state,
            &key,
            PyValue::Dict(vec![
                ("fp".into(), PyValue::Str(text.to_owned())),
                ("last".into(), PyValue::Float(ctx.now)),
            ]),
        );
        save(ctx.state_path, &state);
        // #12291: the owner's name comes from config, never a literal.
        lines.push(format!(
            "REMINDERS DUE (fired, not acked; act on them this turn, the footer carries them until {owner} acks with `ack <id>`): {text}"
        ));
    }
    Ok(lines)
}

/// The first block of `build_output`: owner signal, pending line, level line
/// (the owner's level, or a secondary user's own, #13855).
fn state_lines(
    d: &PyValue,
    owner: bool,
    src: &dyn Sources,
    ctx: &Context,
    out: &mut Built,
    parts: &mut Vec<String>,
) -> Result<(), PyErr> {
    let session = session_of(d);
    let signal = (if owner {
        src.record_signal(ctx.now)
    } else {
        Ok(())
    })
    .and_then(|()| src.sync_signal(ctx.now));
    if let Err(e) = signal {
        out.stderr
            .push(format!("owner signal not recorded: {}", e.repr()));
    }
    let items = match loads(&src.pending()?) {
        Ok(PyValue::List(items)) => items,
        Ok(other) => {
            return Err(PyErr::new(
                "TypeError",
                format!(
                    "pending is a {}, not a list",
                    crate::pyval::type_name(&other)
                ),
            ));
        }
        Err(e) => return Err(PyErr::new("ValueError", e.py_str())),
    };
    let (us, reason) = src.effective(ctx.now)?;
    let queued = || src.queued_in_questions();
    if let Some(line) = decide(
        &items,
        ctx.state_path,
        &session,
        ctx.now,
        &us,
        &reason,
        &queued,
    )? {
        parts.push(line);
    }
    // #13855: a secondary user's turn reads that user's level, never the owner's.
    let tline = turn_speaker(ctx.state_path, &session, d).and_then(|who| {
        let level = match &who {
            None => src.level()?,
            Some(PyValue::Str(name)) => src.user_level(name)?,
            Some(_) => crate::technical_level::DEFAULT.to_owned(),
        };
        let who = who.as_ref().map(py_str);
        level_line(ctx.state_path, &session, &level, ctx.now, who.as_deref())
    });
    match tline {
        Ok(Some(t)) => parts.push(t),
        Ok(None) => {}
        Err(e) => out
            .stderr
            .push(format!("technical level line failed: {}", e.repr())),
    }
    Ok(())
}

/// Why: the script's whole per-turn context, line by line, each under the
/// guard the script gives it.
/// What: `build_output(d, now)`: `None` for a non-dict input or a subagent
/// (`agent_id`). Else, in order: [`GUARDED_LINE`] for a prompt `staged` takes
/// from the owner (#13875), owner signal, pending line and level line
/// (an `OSError` from a source skips the rest of this block), the unread
/// block, the `NAMES` line (owner turns), the intake line, the reminder lines,
/// the stalled lines (UserPromptSubmit), the model-case tick; then
/// `{"hookSpecificOutput": {"hookEventName": <event or PostToolUse>,
/// "additionalContext": <lines>}}` when any line was produced.
/// The stderr lines land in `out` as they are written, so a raise keeps them.
/// Test: `pending_build_output_matches_python_goldens`,
/// `pending_output_stderr_survives_a_raise`.
///
/// # Errors
/// A raise the script does not guard (the pending block raising anything but
/// an `OSError`); the hook then prints nothing.
pub(crate) fn build_output(
    d: &PyValue,
    staged: bool,
    src: &dyn Sources,
    ctx: &Context,
    out: &mut Built,
) -> Result<(), PyErr> {
    if !matches!(d, PyValue::Dict(_)) || has(d, "agent_id") {
        return Ok(());
    }
    let session = session_of(d);
    let mut parts = Vec::new();
    let owner = owner_prompt(d) && !staged;
    if guarded(d, staged) {
        parts.push(GUARDED_LINE.to_owned());
    }
    // The script's `except OSError: pass` around the state block.
    if let Err(e) = state_lines(d, owner, src, ctx, out, &mut parts)
        && !e.is_os_error()
    {
        return Err(e);
    }
    match src.inject_block(ctx.now).and_then(|b| {
        throttle(
            ctx.state_path,
            &format!("unread:{session}"),
            &b,
            is_prompt(d),
            ctx.now,
        )
    }) {
        Ok(Some(b)) => parts.push(b),
        Ok(None) => {}
        Err(e) => parts.push(format!("PM MESSAGES: unread check failed ({})", e.line())),
    }
    if owner {
        let prompt = get(d, "prompt")
            .filter(|v| truthy(v))
            .map_or_else(String::new, py_str);
        if let Ok(names) = src.resolve_names(&prompt)
            && !names.is_empty()
        {
            parts.push(names);
        }
    }
    // #12291: an `intake()` failure is already one stderr line from the live
    // source; a failed throttle (a corrupt `intake:<session>` entry) has none.
    match src.intake() {
        Ok(t) => match throttle(
            ctx.state_path,
            &format!("intake:{session}"),
            &t,
            false,
            ctx.now,
        ) {
            Ok(Some(t)) => parts.push(t),
            Ok(None) => {}
            Err(e) if src.quiet_intake_failure() => out
                .stderr
                .push(format!("hooks: live: intake throttle: {}", e.line())),
            Err(e) => parts.push(format!("INSTRUCTIONS INTAKE: check failed ({})", e.line())),
        },
        Err(_) if src.quiet_intake_failure() => {}
        Err(e) => parts.push(format!("INSTRUCTIONS INTAKE: check failed ({})", e.line())),
    }
    match reminder_lines(d, owner, src, ctx) {
        Ok(lines) => parts.extend(lines),
        Err(e) => parts.push(format!("REMINDERS: check failed ({})", e.line())),
    }
    if is_prompt(d) {
        let stalled = src.stalled_line().and_then(|sl| {
            if !sl.is_empty() {
                parts.push(sl);
            }
            src.unasked_line()
        });
        match stalled {
            Ok(ul) if !ul.is_empty() => parts.push(ul),
            Ok(_) => {}
            Err(e) => out
                .stderr
                .push(format!("stalled line failed: {}", e.repr())),
        }
    }
    if let Err(e) = src.tick(ctx.now) {
        out.stderr
            .push(format!("model_cases tick failed: {}", e.repr()));
    }
    if parts.is_empty() {
        return Ok(());
    }
    out.stdout = Some(context_json(d, &parts.join("\n")));
    Ok(())
}

/// Whether `d` is a prompt that reads as the owner's while a request is staged.
fn guarded(d: &PyValue, staged: bool) -> bool {
    staged && matches!(d, PyValue::Dict(_)) && !has(d, "agent_id") && owner_prompt(d)
}

/// The `hookSpecificOutput` document that adds `text` to the context.
fn context_json(d: &PyValue, text: &str) -> String {
    let event = get(d, "hook_event_name")
        .filter(|v| truthy(v))
        .map_or_else(|| "PostToolUse".to_owned(), py_str);
    let json = PyValue::Dict(vec![(
        "hookSpecificOutput".into(),
        PyValue::Dict(vec![
            ("hookEventName".into(), PyValue::Str(event)),
            ("additionalContext".into(), PyValue::Str(text.to_owned())),
        ]),
    )]);
    dumps(&json, None, true)
}

/// Why: the hook's whole contract is stdout and exit code.
/// What: `main()`: stdin that is not UTF-8 JSON reads as `{}` (the script's
/// `except ValueError`), [`build_output`] runs, its JSON is the stdout and
/// its stderr lines are [`Outcome::warning`]. An unguarded raise prints
/// nothing and is [`Outcome::error`], with the stderr lines written before it
/// still in [`Outcome::warning`]. Exit is always 0.
/// Test: `pending_build_output_matches_python_goldens`, `pending_output_error_arms`,
/// `pending_output_stderr_survives_a_raise`.
pub fn run(stdin: &[u8], src: &dyn Sources, ctx: &Context) -> Outcome {
    run_guarded(stdin, false, src, ctx)
}

/// Why: #13875: the secondary guard runs after this hook and names the sender
/// only in the context it adds, so the prompt alone reads as the owner's.
/// What: [`run`]; with `staged` (the guard has a request staged, or that cannot
/// be ruled out) a prompt is not the owner's: no owner signal, no reminder ack,
/// no `NAMES` line, and [`GUARDED_LINE`] first in the context, also when a
/// raise drops the rest.
/// Test: `a_guarded_prompt_gives_no_owner_signal_and_acks_nothing`,
/// `a_guarded_prompt_keeps_its_line_past_a_raise`.
pub fn run_guarded(stdin: &[u8], staged: bool, src: &dyn Sources, ctx: &Context) -> Outcome {
    let d = std::str::from_utf8(stdin)
        .ok()
        .and_then(|t| loads(t).ok())
        .unwrap_or(PyValue::Dict(Vec::new()));
    // #12291: `built` outlives the result, so a raise keeps the stderr lines.
    let mut built = Built::default();
    let r = build_output(&d, staged, src, ctx, &mut built);
    let warning = (!built.stderr.is_empty()).then(|| built.stderr.join("\n"));
    let mut out = Outcome::from_result(
        r.map(|()| built.stdout)
            .map_err(|e| HookError::Raised(e.line())),
    );
    out.warning = warning;
    // #13875: the guard may add no marker of its own, so this line never drops.
    if out.error.is_some() && guarded(&d, staged) {
        out.stdout = context_json(&d, GUARDED_LINE);
    }
    out
}
