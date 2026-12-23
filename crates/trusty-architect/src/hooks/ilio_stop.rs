//! The port of `ilio-stop.py`: the Architect's Stop hook for the IL response
//! model (#12291 W3c-2).
//!
//! Why: a turn that is not owner-facing must end with a valid ```` ```il ````
//! block, or the turn retries; every text turn records one metrics row.
//! What: [`run`] reads the hook JSON and the last assistant text. It loads the
//! ledger, checks the block ([`crate::il::ilio::dry::check_all`], first line), records one
//! row in `metrics.jsonl` (#12502: plus, #12294, one `warn` row for an accepted
//! block with a 241-400 character line, unless another verb warned it), hands a passing block (or one failing only on
//! ORDER) to [`Context::apply`], and in enforce mode (`ILIO_MODE`, default
//! `enforce`) blocks with the reject line, at most `ILIO_MAX_REJECTS` (2)
//! times per turn; the next Stop passes and logs to `stop-pass.log`.
//! Subagents, headless runs and any error print nothing (fail open).
//!
//! Departures, each marked `// #12291:` at its site:
//! - writes (`metrics.jsonl`, `stop-rejects.json`, `stop-pass.log`) go to
//!   [`Context::dir`]: `ilio_dir()` when the router writes live, a shadow
//!   otherwise (#12599 PR 5, `hooks::live_writes`); `r-library.json` is
//!   always read from `$ILIO_DIR` or `<checkout>/local/ilio`;
//! - the ledger apply is [`Context::apply`] (the Python `ilio.apply_block`
//!   when live, a no-op in the shadow), and its failure line goes to
//!   [`Outcome::warning`] (the script's stderr);
//! - a numeric `transcript_path` is refused, as in `dash_footer_stop`;
//! - #13005: the check is `check_all`'s first line, as the script's
//!   `ilio.check` is: the grammar pass, then `plan_block` with its dry run
//!   (the dry run's commit runs on a copy of the resolved ledger directory).
//!
//! Test: `ilio_stop_matches_python_goldens`, `ilio_stop_first_reject_is_check_all_at_the_freeze`
//! (tests/hooks_w3c2_parity.rs),
//! `ilio_stop_error_arms_fail_open` (tests/hooks_fail_open.rs).

use std::io::Write as _;
use std::path::{Path, PathBuf};

use crate::hooks::py::{non_owner, py_int_text};
use crate::hooks::transcript::{join_text, lines, record_err};
use crate::hooks::{HookError, Outcome, hook_object, ilio_start, stdin_text};
use crate::il::ilio::dry::check_all;
use crate::il::ilio::warn::{log_warnings, warn_all};
use crate::il::ilio::{Lib, parse_block};
use crate::il::store::{Where, load_state, resolve_with};
use crate::il::time::fmt_sec;
use crate::pyjson_load::{PyInt, PyValue, loads};
use crate::pystr::strip;
use crate::pyval::{dumps, get, has, is_str, py_str, truthy, type_name};

/// `MAX_REJECTS`: rejections per turn before a Stop passes.
pub const MAX_REJECTS: i64 = 2;
/// `FIX["NO-BLOCK"]`: the fix appended to a NO-BLOCK reject.
pub const FIX_NO_BLOCK: &str = "end the turn with one ```il block (task, done, pct, next)";
/// #12502: `OWNER_FOOTER`, the marker `dash-footer-stop.py` requires on an owner-facing reply.
pub const OWNER_FOOTER: &str = "Dashboard: [local](";

/// What [`run`] reads besides the hook payload.
pub struct Context<'a> {
    /// The process environment.
    pub env: &'a dyn Fn(&str) -> Option<String>,
    /// The directory a relative `transcript_path` resolves against.
    pub cwd: &'a Path,
    /// The Architect checkout (the script's `REPO`).
    pub checkout: &'a Path,
    /// Where the hook's own files are written: `ilio_dir()`, or a shadow of it.
    // #12599 PR 5: live in the router; a shadow for the named verb.
    pub dir: &'a Path,
    /// The clock, epoch seconds.
    pub now: f64,
    /// The tmux session of a pane (`datg._tmux_session`).
    pub pane_session: &'a dyn Fn(&str) -> Option<String>,
    /// `ilio.apply_block(text)`; an `Err` is the script's caught exception text.
    pub apply: &'a dyn Fn(&str) -> Result<(), String>,
}

impl Context<'_> {
    fn var(&self, k: &str) -> Option<String> {
        (self.env)(k)
    }

    /// `os.environ.get(k) or default`.
    fn var_or(&self, k: &str, default: PathBuf) -> PathBuf {
        self.var(k)
            .filter(|v| !v.is_empty())
            .map_or(default, PathBuf::from)
    }
}

fn write_err(path: &Path, e: &std::io::Error) -> HookError {
    HookError::Write {
        path: path.to_path_buf(),
        msg: e.to_string(),
    }
}

/// Why: the block judged is the one in the reply the turn ends with.
/// What: `last_text(path)`: the text blocks of the last `assistant` record
/// whose `message` is an object, joined; a string `content` as is. A line
/// that is not JSON is skipped; one that is JSON but not an object raises.
/// Test: `ilio_stop_matches_python_goldens` (`skips-bad-json`, `*-raises`).
///
/// # Errors
/// [`HookError::Read`], [`HookError::Encoding`], [`HookError::Record`].
pub fn last_text(path: &Path) -> Result<String, HookError> {
    let mut last: Option<PyValue> = None;
    for (i, raw) in lines(path)?.iter().enumerate() {
        let Ok(rec) = loads(raw) else { continue };
        if !matches!(rec, PyValue::Dict(_)) {
            let msg = format!(
                "AttributeError: '{}' object has no attribute 'get'",
                type_name(&rec)
            );
            return Err(record_err(path, i + 1, msg));
        }
        if is_str(get(&rec, "type"), "assistant")
            && let Some(m @ PyValue::Dict(_)) = get(&rec, "message")
        {
            last = Some(m.clone());
        }
    }
    let content = last.as_ref().and_then(|m| get(m, "content"));
    match content {
        Some(PyValue::Str(s)) => Ok(s.clone()),
        Some(PyValue::List(b)) => join_text(b, "").map_err(|m| record_err(path, 0, m)),
        None | Some(PyValue::Dict(_)) => Ok(String::new()),
        Some(v) if !truthy(v) => Ok(String::new()),
        Some(v) => Err(record_err(
            path,
            0,
            format!("TypeError: '{}' object is not iterable", type_name(v)),
        )),
    }
}

/// The prompt text of one record, or `None` when the record is no prompt.
fn prompt_of(rec: &PyValue) -> Result<Option<PyValue>, String> {
    if is_str(get(rec, "type"), "attachment") {
        let a = get(rec, "attachment").filter(|a| matches!(a, PyValue::Dict(_)));
        let queued = a.is_some_and(|a| is_str(get(a, "type"), "queued_command"));
        return Ok(Some(
            a.filter(|_| queued)
                .and_then(|a| get(a, "prompt"))
                .cloned()
                .unwrap_or(PyValue::Null),
        ));
    }
    if !is_str(get(rec, "type"), "user") || has(rec, "isMeta") {
        return Ok(None);
    }
    match get(rec, "message") {
        Some(m @ PyValue::Dict(_)) => Ok(Some(get(m, "content").cloned().unwrap_or(PyValue::Null))),
        Some(m) if truthy(m) => Err(format!(
            "AttributeError: '{}' object has no attribute 'get'",
            type_name(m)
        )),
        _ => Ok(Some(PyValue::Null)),
    }
}

/// Why: a machine prompt (poll, relay, MCP message) owes an il block; an
/// owner prompt does not, and the reject counter is keyed by its position.
/// What: `last_prompt_raw(path)`: `(index, text)` of the last user message or
/// queued command with non-blank text, `(-1, "")` for none; a message holding
/// a `tool_result` block is skipped; list content joins its text blocks.
/// Test: `ilio_stop_matches_python_goldens` (`prose-queued`,
/// `tool-result-skipped`, `meta-skipped`, `list-prompt`, `prompt-*-raises`).
///
/// # Errors
/// [`HookError::Read`], [`HookError::Encoding`], or [`HookError::Record`]
/// where the script raises.
pub fn last_prompt_raw(path: &Path) -> Result<(i64, String), HookError> {
    let (mut idx, mut last) = (-1_i64, String::new());
    for (i, raw) in lines(path)?.iter().enumerate() {
        let Ok(rec @ PyValue::Dict(_)) = loads(raw) else {
            continue;
        };
        let Some(c) = prompt_of(&rec).map_err(|m| record_err(path, i + 1, m))? else {
            continue;
        };
        let text = match c {
            PyValue::List(blocks) => {
                let tool = blocks.iter().any(|b| is_str(get(b, "type"), "tool_result"));
                if tool {
                    continue;
                }
                join_text(&blocks, "\n").map_err(|m| record_err(path, i + 1, m))?
            }
            PyValue::Str(s) => s,
            _ => continue,
        };
        if !strip(&text).is_empty() {
            (idx, last) = (i64::try_from(i).unwrap_or(i64::MAX), text);
        }
    }
    Ok((idx, last))
}

/// `ilio.main(["record", session])`: one metrics row, appended.
fn record(
    ctx: &Context,
    text: &str,
    err: Option<&str>,
    rows: Option<usize>,
    free: bool,
) -> Result<(), HookError> {
    let session = ctx
        .var("ILIO_SESSION")
        .unwrap_or_else(|| "tm-architect".into());
    let reject = err.and_then(|e| e.split(' ').nth(1)).unwrap_or("");
    let n = |v: usize| PyValue::Int(PyInt::Small(i64::try_from(v).unwrap_or(i64::MAX)));
    let row = PyValue::Dict(vec![
        ("ts".into(), PyValue::Str(fmt_sec(ctx.now as i64))),
        ("session".into(), PyValue::Str(session)),
        ("has_block".into(), PyValue::Bool(rows.is_some())),
        ("valid".into(), PyValue::Bool(err.is_none())),
        ("reject".into(), PyValue::Str(reject.into())),
        ("chars".into(), n(text.chars().count())),
        ("fields".into(), n(rows.unwrap_or(0))),
        ("free".into(), PyValue::Bool(free)),
    ]);
    std::fs::create_dir_all(ctx.dir).map_err(|e| write_err(ctx.dir, &e))?;
    let path = ctx.dir.join("metrics.jsonl");
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| write_err(&path, &e))?;
    writeln!(f, "{}", dumps(&row, None, true)).map_err(|e| write_err(&path, &e))
}

/// `n >= limit` for a counter value; a non-number is the script's `TypeError`.
fn count_of(n: &PyValue) -> Result<f64, HookError> {
    match n {
        PyValue::Bool(_) | PyValue::Int(PyInt::Small(_)) | PyValue::Float(_) => {
            crate::hooks::py::py_float(n).map_err(|e| HookError::Raised(e.line()))
        }
        other => Err(HookError::Raised(format!(
            "TypeError: '>=' not supported between instances of '{}' and 'int'",
            type_name(other)
        ))),
    }
}

/// Why: the loop guard: a turn is rejected at most `ILIO_MAX_REJECTS` times.
/// What: `allow_reject(key)`: reads `stop-rejects.json` (unreadable or not
/// JSON reads as `{}`); at the limit, appends a `passed after` line to
/// `stop-pass.log` and returns false; else keeps the last 50 keys, counts one
/// more for `key`, writes the file and returns true. A failure raises before
/// the count is written, so a run that reports a block always counted it.
/// Test: `ilio_stop_matches_python_goldens` (`poll-*` cases),
/// `ilio_stop_error_arms_fail_open`.
///
/// # Errors
/// A file that is JSON but not an object, a count that is not a number, an
/// `ILIO_MAX_REJECTS` that is not an integer, a write that fails.
fn allow_reject(ctx: &Context, key: &str) -> Result<bool, HookError> {
    let path = ctx.dir.join("stop-rejects.json");
    let read = std::fs::read(&path)
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
        .and_then(|t| loads(&t).ok());
    let mut d = match read {
        None => Vec::new(),
        Some(PyValue::Dict(d)) => d,
        Some(other) => return Err(HookError::Raised(crate::hooks::py::no_get(&other).line())),
    };
    let zero = PyValue::Int(PyInt::Small(0));
    let n = d
        .iter()
        .find(|(k, _)| k == key)
        .map_or(&zero, |(_, v)| v)
        .clone();
    let limit = match ctx.var("ILIO_MAX_REJECTS") {
        Some(s) => py_int_text(&s).map_err(|e| HookError::Raised(e.line()))?,
        None => MAX_REJECTS,
    };
    let count = count_of(&n)?;
    if count >= limit as f64 {
        let log = ctx.dir.join("stop-pass.log");
        let line = format!(
            "{} passed after {} rejections: {key}\n",
            fmt_sec(ctx.now as i64),
            py_str(&n)
        );
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log)
            .map_err(|e| write_err(&log, &e))?;
        f.write_all(line.as_bytes())
            .map_err(|e| write_err(&log, &e))?;
        return Ok(false);
    }
    let skip = d.len().saturating_sub(50);
    d.drain(..skip);
    let next = match n {
        PyValue::Float(f) => PyValue::Float(f + 1.0),
        _ => PyValue::Int(PyInt::Small(count as i64 + 1)),
    };
    crate::hooks::pending_dedupe::set(&mut d, key, next);
    std::fs::create_dir_all(ctx.dir).map_err(|e| write_err(ctx.dir, &e))?;
    std::fs::write(&path, dumps(&PyValue::Dict(d), None, true))
        .map_err(|e| write_err(&path, &e))?;
    Ok(true)
}

/// `decide(hook)`: the block reason or `None`; the apply failure line goes to
/// `warning` as it happens, so it survives a later raise.
fn decide(
    hook: &PyValue,
    ctx: &Context,
    warning: &mut Option<String>,
) -> Result<Option<String>, HookError> {
    if has(hook, "agent_id") || ctx.var("CLAUDE_CODE_SESSION_ATTENDED").as_deref() == Some("0") {
        return Ok(None);
    }
    let path = match get(hook, "transcript_path") {
        Some(PyValue::Str(s)) => ctx.cwd.join(s),
        // #12291: a number is a file descriptor to the script's `open`; refused here.
        _ => return Err(HookError::TranscriptPath),
    };
    let text = last_text(&path)?;
    if strip(&text).is_empty() {
        return Ok(None);
    }
    let w = Where {
        project: PathBuf::from(ilio_start::project(ctx.env, ctx.checkout)),
        state_dir: ctx
            .var("DATG_STATE_DIR")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from),
        env_session: ctx.var("DATG_SESSION"),
        tmux_pane: ctx.var("TMUX_PANE"),
        ..Where::default()
    };
    let paths = resolve_with(&w, ctx.pane_session).map_err(|e| HookError::Ledger(e.to_string()))?;
    let st = load_state(&paths).map_err(|e| HookError::Ledger(e.to_string()))?;
    let lib = Lib::load(Some(
        &ctx.var_or("ILIO_DIR", ctx.checkout.join("local").join("ilio")),
    ));
    let rows = parse_block(&text);
    // `record` checks every text turn; `decide` keeps the reject for a block or a machine prompt.
    // #13005: `ilio.check` is `check_all(...)[0]`, planning and the dry run included.
    let clock = crate::FakeClock::new(ctx.now);
    let mut octx = crate::il::ops::Ctx {
        clock: &clock,
        env_session: ctx.var("DATG_SESSION").unwrap_or_default(),
        warnings: Vec::new(),
    };
    let who = ctx.var("ILIO_WHO").unwrap_or_else(|| "tm-architect".into());
    let ledger = crate::il::Ledger::new(paths);
    let full = check_all(&text, &st, &lib, &who, &mut octx, Some(&ledger))
        .map_err(|e| HookError::Ledger(e.to_string()))?
        .into_iter()
        .next();
    let (pidx, prompt) = last_prompt_raw(&path)?;
    // #12502 (baseline 57cb71a473): a reply ending in the dashboard footer is owner-facing,
    // even when a poll line landed mid-turn as the last prompt.
    let machine = non_owner(&prompt) && !text.contains(OWNER_FOOTER);
    let err = if rows.is_some() || machine {
        full.clone()
    } else {
        None
    };
    let free = rows
        .iter()
        .flatten()
        .any(|(k, v)| k == "done" && v.starts_with("free:"));
    record(
        ctx,
        &text,
        full.as_deref(),
        rows.as_ref().map(Vec::len),
        free,
    )?;
    if rows.is_some() && full.is_none() {
        // #12502, #12294: one `warn` row per accepted block with a 241-400 character line; prints nothing.
        let session = ctx
            .var("ILIO_SESSION")
            .unwrap_or_else(|| "tm-architect".into());
        let lines = warn_all(&text);
        if let Err(e) = log_warnings(ctx.dir, "stop", &session, &lines, &text, ctx.now) {
            *warning = Some(format!("ilio: warning not logged: {e}"));
        }
    }
    let applies = err
        .as_deref()
        .is_none_or(|e| e.starts_with("IL-REJECT ORDER"));
    if applies && rows.is_some() {
        // #12599 PR 5: the apply is the caller's (Python when live, a no-op in the shadow).
        // #12291: written before `allow_reject` can raise, as the script's stderr is.
        if let Err(e) = (ctx.apply)(&text) {
            *warning = Some(format!("ilio-stop: apply failed: {e}"));
        }
    }
    let enforce = ctx.var("ILIO_MODE").unwrap_or_else(|| "enforce".into()) == "enforce";
    if let Some(e) = err.filter(|_| enforce) {
        let sid = get(hook, "session_id").map_or_else(String::new, py_str);
        if allow_reject(ctx, &format!("{sid}:{pidx}"))? {
            let code = e
                .strip_prefix("IL-REJECT ")
                .and_then(|r| r.split(' ').next());
            let reason = if code == Some("NO-BLOCK") && !e.contains(FIX_NO_BLOCK) {
                format!("{e} ({FIX_NO_BLOCK})")
            } else {
                e
            };
            return Ok(Some(reason));
        }
    }
    Ok(None)
}

/// Why: the hook's whole contract is stdout and exit code.
/// What: `main()`: parses stdin, decides, and prints
/// `{"decision": "block", "reason": ...}` for a reason. Any error prints
/// nothing (fail open) and is kept in [`Outcome::error`]; the apply failure
/// line is [`Outcome::warning`], on the error arm too. Exit is always 0.
/// Nothing is sent.
/// Test: `ilio_stop_matches_python_goldens`, `ilio_stop_error_arms_fail_open`,
/// `ilio_stop_apply_warning_survives_a_raise`.
pub fn run(stdin: &[u8], ctx: &Context) -> Outcome {
    // #12291: the warning lives outside the result, so an `Err` keeps it.
    let mut warning = None;
    let r = stdin_text(stdin)
        .and_then(hook_object)
        .and_then(|hook| decide(&hook, ctx, &mut warning));
    let mut out = Outcome::from_result(r.map(|reason| {
        reason.map(|reason| {
            dumps(
                &PyValue::Dict(vec![
                    ("decision".into(), PyValue::Str("block".into())),
                    ("reason".into(), PyValue::Str(reason)),
                ]),
                None,
                true,
            )
        })
    }));
    out.warning = warning;
    out
}
