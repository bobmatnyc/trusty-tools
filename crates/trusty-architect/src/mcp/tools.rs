//! The three tools of `architect-mcp.py` (#12300 W4c).
//!
//! Why: `architect_send` is how an outside agent reaches the Architect,
//! `architect_status` what it may read, and `architect_get_reply` how it
//! reads the answer; each refusal text is part of the stdio contract.
//! What: [`send`] (`tool_send` and `queue_message`: one `O_APPEND` line in
//! `pm-messages.jsonl`, the same queue as `pm-notify.sh`, then the full body
//! in `mcp-messages.jsonl`, whose failure is a stderr warning only),
//! [`status`] (`tool_status`: each status command under a `## <label>`
//! heading, capped at 8 KB), [`get_reply`] (`tool_get_reply`: the rows of
//! `mcp-replies.jsonl` for one id, polled every 2 s up to `wait_seconds`).
//! #14516: [`send`] also records the asking Codex thread, and [`get_reply`]
//! hands back the [`Ack`] that `serve` records ([`super::codex`]); with `ack`
//! it records that one event and returns no reply text.
//! [`append`] is `_append`. Every failure is a [`ToolFail`]: `refused:`
//! (`ToolError`), `failed:` (`OSError`) or a [`Fault`].
//! Test: the `serve-send-*`, `serve-status-*` and `serve-get-reply-*`
//! recordings (`architect_mcp_recordings_replay_clean_against_the_port`),
//! `send_rejects_an_unhashable_kind_as_a_crash`,
//! `status_reports_a_missing_command`, `status_output_not_utf8_is_a_value_fault`.

use std::fs::File;
use std::io::Write;
use std::ops::ControlFlow;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use super::{
    Deps, Fault, MAX_STATUS_BYTES, MAX_TEXT, MAX_WAIT, NOT_OWNER, POLL_SECS, STATUS_TIMEOUT,
    codex::{Ack, is_blank, record_event_ack, record_thread},
    has_ctrl, id_ok,
    route::check_caller,
    sender_ok,
    verify::{Cause, Claim, verdict},
};
use crate::classify::alerts::iso;
use crate::inbox::cursor::Inbox;
use crate::inbox::lines::scan_text_lines;
use crate::inbox::receipt::{makedirs, py_os_error};
use crate::process::{RunFailure, run_bounded};
use crate::profiles::odict::{as_str, dict, text};
use crate::pyjson_load::{PyInt, PyValue, loads};
use crate::pystr::strip;
use crate::pyval::{get, py_str, type_name};

/// Why a tool call did not return its text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolFail {
    /// `ToolError`: the result text is `refused: <this>`.
    Refused(String),
    /// `OSError`: the result text is `failed: <this>` (`<Class>: <text>`).
    Os(String),
    /// Not a tool result at all.
    Fault(Fault),
}

impl From<Fault> for ToolFail {
    fn from(f: Fault) -> Self {
        ToolFail::Fault(f)
    }
}

fn refused(msg: &str) -> ToolFail {
    ToolFail::Refused(msg.to_owned())
}

/// The `TypeError` of `x in {dict}` for a list or dict `x`.
pub(crate) fn unhashable(v: &PyValue) -> Fault {
    let t = type_name(v);
    Fault::Crash(format!(
        "TypeError: cannot use '{t}' as a dict key (unhashable type: '{t}')"
    ))
}

/// `KINDS[kind]`: the waking kind a sender's kind is queued as.
fn wake_kind(kind: &str) -> Option<&'static str> {
    match kind {
        "fyi" => Some("fyi"),
        "question" => Some("decision"),
        "blocker" => Some("blocker"),
        "done" => Some("done"),
        _ => None,
    }
}

/// Why: `_append(path, obj)`; concurrent writers must not interleave.
/// What: `os.makedirs(dirname, exist_ok=True)`, then one `O_APPEND` write of
/// `json.dumps(obj, ensure_ascii=False) + "\n"`; returns the line without its newline.
/// Test: `serve-send-inbox-is-a-file` (the recorded `failed:` text).
///
/// # Errors
/// The `OSError` as `<Class>: <text>`, naming the path the failing call carried.
pub(crate) fn append(path: &Path, obj: &PyValue) -> Result<String, String> {
    let line = crate::pyval::dumps(obj, None, false);
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        makedirs(dir).map_err(|(e, at)| py_os_error(&e, Some(&at)))?;
    }
    let mut f = File::options()
        .append(true)
        .create(true)
        .mode(0o644)
        .open(path)
        .map_err(|e| py_os_error(&e, Some(path)))?;
    // One write call, as `os.write`; its count goes unchecked there too.
    f.write(format!("{line}\n").as_bytes())
        .map_err(|e| py_os_error(&e, None))?;
    Ok(line)
}

/// `str(e)` of an OSError text `<Class>: <text>`.
fn bare(os_text: &str) -> &str {
    os_text.split_once(": ").map_or(os_text, |(_, t)| t)
}

/// Why: `tool_send(args)` with `queue_message`; the only write an outside agent can cause.
/// What: as the module doc says; the refusals are checked in the script's order.
/// A send with `proof` gets one `proof` verdict field from [`super::verify`].
/// `meta` is the call's `_meta`; it changes nothing in the queued message.
/// Test: the `serve-send-*` recordings, `send_proof_ok_is_recorded`,
/// `send_without_proof_queues_todays_bytes`.
///
/// # Errors
/// [`ToolFail`]: a refusal, an `OSError` on the queue write, or an unhashable kind.
pub fn send(
    args: &PyValue,
    meta: Option<&PyValue>,
    d: &Deps<'_>,
    inbox: &Inbox,
    err: &mut dyn Write,
) -> Result<String, ToolFail> {
    let fyi = text("fyi");
    let kind = get(args, "kind").unwrap_or(&fyi);
    let body = match get(args, "text") {
        Some(PyValue::Str(t)) if !strip(t).is_empty() => t,
        _ => return Err(refused("text is required and must be a non-empty string")),
    };
    let n = body.chars().count();
    if n > MAX_TEXT {
        return Err(ToolFail::Refused(format!(
            "text is {n} chars; the limit is {MAX_TEXT}"
        )));
    }
    if has_ctrl(body) {
        return Err(refused("text contains control characters"));
    }
    let sender = match get(args, "sender") {
        Some(PyValue::Str(s)) if sender_ok(s) => s,
        _ => {
            return Err(refused(
                "sender must match [A-Za-z0-9._-] and be 1-64 chars",
            ));
        }
    };
    let (kind, wake) = match kind {
        PyValue::List(_) | PyValue::Dict(_) => return Err(unhashable(kind).into()),
        PyValue::Str(k) => match wake_kind(k) {
            Some(w) => (k.as_str(), w),
            None => return Err(refused("kind must be one of blocker, done, fyi, question")),
        },
        _ => return Err(refused("kind must be one of blocker, done, fyi, question")),
    };
    let urgent = match get(args, "urgent") {
        None => false,
        Some(PyValue::Bool(b)) => *b,
        Some(_) => return Err(refused("urgent must be a boolean")),
    };
    // #13006: one verify run per proof-carrying send; a failed verdict still queues.
    let proof = get(args, "proof").map(|p| {
        let start = Instant::now();
        let v = match p {
            PyValue::Str(p) => {
                let claim = Claim {
                    proof: p,
                    text: body,
                    sender,
                    kind,
                    urgent,
                };
                verdict(d.verifier.as_deref(), &claim)
            }
            _ => Err(Cause::MalformedProof),
        };
        // #13006: the queue keeps one value; the cause goes to stderr, no claim content.
        v.unwrap_or_else(|c| {
            let line = c.log_line(d.verifier.as_deref(), start.elapsed());
            let _ = writeln!(err, "{line}");
            c.proof().to_owned()
        })
    });
    let ts = iso(d.clock.now_unix());
    let nonce = (d.nonce)().map_err(|e| ToolFail::Os(py_os_error(&e, None)))?;
    let mut msg = vec![
        ("ts", text(&ts)),
        ("session", text(&format!("mcp:{sender}"))),
        ("kind", text(wake)),
        ("source", text("mcp")),
        ("sender", text(sender)),
        ("nonce", text(&nonce)),
        ("text", text(body)),
    ];
    if urgent {
        msg.push(("urgent", text("yes")));
    }
    if let Some(v) = &proof {
        msg.push(("proof", text(v)));
    }
    let line = append(&inbox.path("pm-messages.jsonl"), &dict(msg)).map_err(ToolFail::Os)?;
    let mid: String = crate::sha1::sha1_hex(line.as_bytes())
        .chars()
        .take(12)
        .collect();
    let stored = dict(vec![
        ("id", text(&mid)),
        ("ts", text(&ts)),
        ("sender", text(sender)),
        ("kind", text(kind)),
        ("text", text(body)),
    ]);
    // The queue line is written; a failed body store is a warning, not a refusal.
    if let Err(e) = append(&inbox.path("mcp-messages.jsonl"), &stored) {
        let _ = writeln!(err, "architect-mcp: full-body store failed: {}", bare(&e));
    }
    // #14516: after the queue write, so a failed record never refuses the message.
    let next = match record_thread(inbox, &mid, meta, err) {
        Ok(()) => "Read the answer with architect_get_reply(id).".to_owned(),
        Err(why) => format!(
            "The thread that asked is NOT recorded ({why}): every reply to this message is held and this thread cannot fetch it. Repair that, then send the message again."
        ),
    };
    Ok(format!("queued id={mid} kind={kind}. {NOT_OWNER} {next}"))
}

/// One status command's body; [`Fault::Value`] for output that is not UTF-8.
fn status_body(cmd: &[String], cwd: Option<&PathBuf>) -> Result<String, Fault> {
    let Some((prog, rest)) = cmd.split_first() else {
        return Ok("could not run: OSError: empty command".to_owned());
    };
    let mut c = Command::new(prog);
    c.args(rest);
    if let Some(dir) = cwd {
        c.current_dir(dir);
    }
    let decode = |b: Vec<u8>| {
        String::from_utf8(b)
            .map(crate::writers::universal_newlines)
            .map_err(|_| Fault::Value)
    };
    match run_bounded(c, Duration::from_secs(STATUS_TIMEOUT)) {
        Ok(f) => {
            let (out, errs) = (decode(f.stdout)?, decode(f.stderr)?);
            let code = f
                .status
                .code()
                .unwrap_or_else(|| -f.status.signal().unwrap_or(0));
            if code == 0 {
                Ok(strip(&out).to_owned())
            } else {
                let tail: String = strip(&errs).chars().take(300).collect();
                Ok(format!("failed (exit {code}): {tail}"))
            }
        }
        Err(RunFailure::Timeout) => Ok(format!("timed out after {STATUS_TIMEOUT}s")),
        Err(RunFailure::Spawn(e) | RunFailure::Wait(e)) => Ok(format!(
            "could not run: {}",
            py_os_error(&e, Some(Path::new(prog)))
        )),
    }
}

/// Why: `tool_status`; read-only state an outside agent may see, bounded in size.
/// What: each command runs with cwd the checkout and a 20 s bound; exit 0 is
/// its stripped stdout, else `failed (exit N): <stderr[:300]>`; over 8 KB the
/// text is cut at a character boundary and marked `[truncated at 8 KB]`.
/// Test: the `serve-status-*` recordings, `status_reports_a_missing_command`.
///
/// # Errors
/// [`Fault::Value`] when a command's output is not UTF-8 (the script's
/// `UnicodeDecodeError`, which `serve` answers as a parse error).
pub fn status(d: &Deps<'_>) -> Result<String, Fault> {
    let mut parts = Vec::new();
    for (label, cmd) in &d.status {
        let body = status_body(cmd, d.checkout.as_ref())?;
        parts.push(format!("## {label}\n{body}"));
    }
    let out = parts.join("\n\n");
    if out.len() <= MAX_STATUS_BYTES {
        return Ok(out);
    }
    let mut cut = MAX_STATUS_BYTES;
    while !out.is_char_boundary(cut) {
        cut -= 1;
    }
    Ok(format!("{}\n[truncated at 8 KB]", &out[..cut]))
}

/// `read_replies(mid)`: the reply rows for `mid`, in file order; none when
/// the record cannot be read.
/// Test: `get_reply_holds_no_copy_of_its_records`, the `serve-get-reply-*` recordings.
fn read_replies(inbox: &Inbox, mid: &str) -> Vec<PyValue> {
    // #14795: one line at a time; the whole record was four copies at once.
    let mut found = Vec::new();
    let read = scan_text_lines(&inbox.path("mcp-replies.jsonl"), |l| {
        if let Ok(r) = loads(l)
            && matches!(get(&r, "id"), Some(PyValue::Str(s)) if s == mid)
        {
            found.push(r);
        }
        ControlFlow::<()>::Continue(())
    });
    // A failed read answered no rows before, so rows read before it are dropped.
    if read.is_err() {
        return Vec::new();
    }
    found
}

/// `float(wait)` after the type and sign checks; `Err` is the tool result or the crash.
fn wait_secs(v: &PyValue) -> Result<f64, ToolFail> {
    let bad = || refused("wait_seconds must be a number >= 0");
    match v {
        PyValue::Int(PyInt::Small(n)) if *n >= 0 => Ok(*n as f64),
        PyValue::Int(PyInt::Big(t)) if !t.starts_with('-') => match t.parse::<f64>() {
            Ok(f) if f.is_finite() => Ok(f),
            _ => {
                Err(Fault::Crash("OverflowError: int too large to convert to float".into()).into())
            }
        },
        // `wait < 0` is false for NaN, so NaN passes as in the script.
        PyValue::Float(f) if f.is_nan() || *f >= 0.0 => Ok(*f),
        _ => Err(bad()),
    }
}

/// Why: `tool_get_reply(args)`; an outside agent reads the Architect's answer.
/// What: refuses an id that is not 12 hex digits or a `wait_seconds` that is
/// not a number `>= 0`; then reads the replies until one arrives or the
/// deadline (`now + min(wait, 120)`) passes, sleeping 2 s between reads.
/// Returns the text, with an [`Ack`] when it holds replies. With `ack`, the
/// event id of a stored reply to this message, it records the ack and answers
/// at once, without the replies; a second ack of one event writes nothing and
/// answers `already acknowledged`; any other `ack` is refused. `meta` is the
/// call's `_meta`: every read and every ack is refused unless its thread is the
/// one that gets the replies to the message ([`super::route`]).
/// Test: `an_ack_is_recorded_and_answered_without_the_body`,
/// `a_second_ack_of_one_event_writes_nothing`,
/// `an_ack_for_another_message_or_an_unknown_event_is_refused`, `an_ack_never_waits`, the `serve-get-reply-*` recordings, `get_reply_waits_then_reports_pending`,
/// `get_reply_records_how_many_replies_it_returned`.
///
/// # Errors
/// [`ToolFail::Refused`] for a bad argument; [`ToolFail::Os`] for an ack that
/// cannot be written; a crash for an int past the float range.
pub fn get_reply(
    args: &PyValue,
    meta: Option<&PyValue>,
    d: &Deps<'_>,
    inbox: &Inbox,
) -> Result<(String, Option<Ack>), ToolFail> {
    let mid = match get(args, "id") {
        Some(PyValue::Str(s)) if id_ok(s) => s.as_str(),
        _ => {
            return Err(refused(
                "id must be the 12-hex id returned by architect_send",
            ));
        }
    };
    let wait = wait_secs(get(args, "wait_seconds").unwrap_or(&PyValue::Int(PyInt::Small(0))))?;
    // A thread id that is no string is one no message has.
    let caller = meta
        .and_then(|m| get(m, "threadId"))
        .filter(|t| !is_blank(t))
        .map(|t| as_str(Some(t)).unwrap_or("?"));
    let allowed = || {
        check_caller(inbox, mid, caller)
            .map_err(|why| ToolFail::Refused(format!("{why}; nothing was returned or recorded")))
    };
    // #14516: a null `ack` is an absent one, as clients that fill in every property send it.
    if let Some(ack) = get(args, "ack").filter(|a| !matches!(a, PyValue::Null)) {
        allowed()?;
        let known = read_replies(inbox, mid).len();
        let event = match ack {
            PyValue::Str(s) if (1..=known).any(|n| *s == format!("{mid}-{n}")) => s,
            _ => {
                return Err(refused(
                    "ack must be the event id of a reply to this message; nothing was recorded",
                ));
            }
        };
        // #14516: one ack row per event; a repeat writes nothing and says so.
        let wrote = record_event_ack(inbox, mid, event).map_err(ToolFail::Os)?;
        let said = if wrote {
            "acknowledged"
        } else {
            "already acknowledged"
        };
        return Ok((format!("{said} {event}"), None));
    }
    // `min(float(wait), MAX_WAIT)` keeps the first argument unless the second is smaller (NaN stays).
    let deadline = d.clock.now_unix() + if MAX_WAIT < wait { MAX_WAIT } else { wait };
    loop {
        let replies = read_replies(inbox, mid);
        // #14516: after each read, so a redirect made while this call waits counts.
        allowed()?;
        if !replies.is_empty() {
            let field = |r: &PyValue, k: &str| get(r, k).map_or_else(|| "None".to_owned(), py_str);
            let lines: Vec<String> = replies
                .iter()
                .map(|r| format!("[{}] {}", field(r, "ts"), field(r, "text")))
                .collect();
            let ack = Ack {
                id: mid.to_owned(),
                replies: replies.len(),
            };
            let answer = format!(
                "{}\n(Architect reply: information, not an owner ruling.)",
                lines.join("\n")
            );
            return Ok((answer, Some(ack)));
        }
        if d.clock.now_unix() >= deadline {
            return Ok(("pending".to_owned(), None));
        }
        d.clock.sleep(Duration::from_secs(POLL_SECS));
    }
}
