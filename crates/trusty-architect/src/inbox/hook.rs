//! The push-notification hook receiver: the port of `notify-supervisor.sh` (#12288).
//!
//! Why: every watched project's Claude Code `Notification` hook runs this; it
//! must never block or fail the watched session, so every failure path ends
//! in exit 0 with nothing printed.
//! What: [`notify_supervisor`] reads the hook payload (as `$(cat)` does: NUL
//! bytes dropped, trailing newlines cut; empty is a no-op), makes the inbox
//! directory, and appends one line per JSON value in the payload to
//! `events.jsonl`: `{ts, session_id, cwd, project, tmux_session, tmux_pane,
//! type, message, display}`, built as the script's `jq -c` program builds it
//! ([`event_lines`]). The tmux session and pane come from the hook's own
//! pane (`TMUX_PANE`), each tmux call bounded at 2 s. The inbox is
//! `ARCHITECT_INBOX_DIR`, else `SUPERVISOR_INBOX_DIR`, else the directory the
//! installer baked into the hook command; with none the hook does nothing.
//! Known gap: a number re-renders as Python's repr (`1e2` as `100.0`) where
//! jq keeps the literal (`1E+2`); the script's no-jq Python fallback is not
//! ported (the jq branch is the one a host with jq runs).
//! Test: `notify_supervisor_matches_the_shell_goldens`,
//! `notify_supervisor_fails_open_on_malformed_input` (tests/inbox_parity.rs).

use std::io::Write;
use std::path::{Path, PathBuf};

use crate::classify::alerts::iso;
use crate::profiles::odict::{dict, get, text};
use crate::pyjson_load::{PyValue, loads};
use crate::pyval::int_text;

/// What the hook reads besides its payload.
pub struct HookEnv<'a> {
    /// The process environment.
    pub env: &'a dyn Fn(&str) -> Option<String>,
    /// `--inbox`, baked in by the installer.
    pub inbox: Option<PathBuf>,
    /// Now, seconds since the epoch.
    pub now: f64,
    /// `command -v tmux` found it.
    pub has_tmux: bool,
    /// `tmux display-message -p [...]`'s stdout, `None` on any failure.
    pub tmux: &'a dyn Fn(&[&str]) -> Option<String>,
}

/// jq's compact string literal: control characters and DEL escaped, the rest raw.
fn jq_str(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if c < ' ' || c == '\u{7f}' => out.push_str(&format!("\\u{:04x}", u32::from(c))),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// `jq -c` rendering of one value.
fn jq_c(v: &PyValue, out: &mut String) {
    match v {
        PyValue::Null => out.push_str("null"),
        PyValue::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        PyValue::Int(i) => out.push_str(&int_text(i)),
        PyValue::Float(f) => out.push_str(&crate::poller::pyfmt::py_float_repr(*f)),
        PyValue::Str(s) => jq_str(s, out),
        PyValue::List(items) => {
            out.push('[');
            for (n, x) in items.iter().enumerate() {
                if n > 0 {
                    out.push(',');
                }
                jq_c(x, out);
            }
            out.push(']');
        }
        PyValue::Dict(pairs) => {
            out.push('{');
            for (n, (k, x)) in pairs.iter().enumerate() {
                if n > 0 {
                    out.push(',');
                }
                jq_str(k, out);
                out.push(':');
                jq_c(x, out);
            }
            out.push('}');
        }
    }
}

/// `.k` on a value: `None` is jq's error (indexing a non-object, non-null).
fn field(v: &PyValue, k: &str) -> Option<PyValue> {
    match v {
        PyValue::Dict(_) => Some(get(v, k).cloned().unwrap_or(PyValue::Null)),
        PyValue::Null => Some(PyValue::Null),
        _ => None,
    }
}

/// `x // d`: `d` when `x` is null or false.
fn alt(x: PyValue, d: PyValue) -> PyValue {
    if matches!(x, PyValue::Null | PyValue::Bool(false)) {
        d
    } else {
        x
    }
}

fn opt(s: &str) -> PyValue {
    if s.is_empty() { PyValue::Null } else { text(s) }
}

/// The script's jq program on one value; `None` where jq raises.
fn event(
    v: &PyValue,
    ts: &str,
    tmux_session: &str,
    tmux_pane: &str,
    project_name: &str,
) -> Option<String> {
    let project = if project_name.is_empty() {
        let PyValue::Str(cwd) = alt(field(v, "cwd")?, text("")) else {
            return None;
        };
        if cwd.is_empty() {
            PyValue::Null
        } else {
            cwd.rsplit('/').next().map_or(PyValue::Null, text)
        }
    } else {
        text(project_name)
    };
    let message = alt(field(v, "message")?, PyValue::Null);
    let name = if !tmux_session.is_empty() {
        tmux_session.to_owned()
    } else {
        match alt(project.clone(), text("")) {
            PyValue::Str(p) if !p.is_empty() => p,
            _ => "unknown-session".to_owned(),
        }
    };
    let PyValue::Str(shown) = alt(message.clone(), text("")) else {
        return None;
    };
    let row = dict(vec![
        ("ts", text(ts)),
        ("session_id", alt(field(v, "session_id")?, PyValue::Null)),
        ("cwd", alt(field(v, "cwd")?, PyValue::Null)),
        ("project", project),
        ("tmux_session", opt(tmux_session)),
        ("tmux_pane", opt(tmux_pane)),
        ("type", alt(field(v, "notification_type")?, PyValue::Null)),
        ("message", message),
        ("display", text(&format!("[{name}]: {shown}"))),
    ]);
    let mut out = String::new();
    jq_c(&row, &mut out);
    Some(out)
}

/// Why: the jq program is the hook's whole contract with the poller's reader.
/// What: one compact line per JSON value of `payload`, in order, stopping at
/// the first value that does not parse or that the program rejects (jq
/// prints what it emitted before the error).
/// Test: `notify_supervisor_matches_the_shell_goldens`.
pub fn event_lines(
    payload: &str,
    ts: &str,
    tmux_session: &str,
    tmux_pane: &str,
    project_name: &str,
) -> Vec<String> {
    let mut out = Vec::new();
    let mut stream = serde_json::Deserializer::from_str(payload).into_iter::<serde_json::Value>();
    let mut start = 0;
    while let Some(Ok(_)) = stream.next() {
        let end = stream.byte_offset();
        let Some(Ok(v)) = payload.get(start..end).map(loads) else {
            break;
        };
        start = end;
        match event(&v, ts, tmux_session, tmux_pane, project_name) {
            Some(line) => out.push(line),
            None => break,
        }
    }
    out
}

/// `basename "$p"`: trailing slashes cut, the last component; `/` for all slashes.
fn basename(p: &str) -> String {
    let t = p.trim_end_matches('/');
    if t.is_empty() {
        return if p.is_empty() {
            String::new()
        } else {
            "/".to_owned()
        };
    }
    t.rsplit('/').next().unwrap_or(t).to_owned()
}

/// The inbox directory the hook writes, by the script's precedence.
pub fn hook_inbox(h: &HookEnv<'_>) -> Option<PathBuf> {
    let set = |k: &str| (h.env)(k).filter(|v| !v.is_empty());
    set("ARCHITECT_INBOX_DIR")
        .or_else(|| set("SUPERVISOR_INBOX_DIR"))
        .map(PathBuf::from)
        .or_else(|| h.inbox.clone())
}

/// Why: the hook body; fail-open by contract, so it returns nothing and never panics on input.
/// What: as the module doc says.
/// Test: `notify_supervisor_matches_the_shell_goldens`, `notify_supervisor_fails_open_on_malformed_input`.
pub fn notify_supervisor(payload: &[u8], h: &HookEnv<'_>) {
    let bytes: Vec<u8> = payload.iter().copied().filter(|b| *b != 0).collect();
    let text_in = String::from_utf8_lossy(&bytes);
    let payload = text_in.trim_end_matches('\n');
    if payload.is_empty() {
        return;
    }
    let Some(dir) = hook_inbox(h) else { return };
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let ts = iso(h.now.floor());
    let set = |k: &str| (h.env)(k).filter(|v| !v.is_empty());
    let (mut session, mut pane) = (String::new(), String::new());
    if (set("TMUX_PANE").is_some() || set("TMUX").is_some()) && h.has_tmux {
        let trim = |s: Option<String>| {
            s.map(|s| s.trim_end_matches('\n').to_owned())
                .unwrap_or_default()
        };
        if let Some(p) = set("TMUX_PANE") {
            session = trim((h.tmux)(&["display-message", "-p", "-t", &p, "#S"]));
            pane = p;
        } else {
            session = trim((h.tmux)(&["display-message", "-p", "#S"]));
            pane = trim((h.tmux)(&["display-message", "-p", "#{pane_id}"]));
        }
    }
    let project = set("CLAUDE_PROJECT_DIR")
        .map(|p| basename(&p))
        .unwrap_or_default();
    let lines = event_lines(payload, &ts, &session, &pane, &project);
    if lines.is_empty() {
        return;
    }
    let file = dir.join("events.jsonl");
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)
    {
        let _ = f.write_all(format!("{}\n", lines.join("\n")).as_bytes());
    }
}

/// The hook command the installer writes: this binary's `notify-supervisor` with the inbox baked in.
pub fn hook_command(exe: &Path, inbox: &Path) -> String {
    let q = |p: &Path| crate::il_agent::pulse::shell_quote(&p.to_string_lossy());
    format!("{} notify-supervisor --inbox {}", q(exe), q(inbox))
}
