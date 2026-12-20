//! Whether a turn was brought in by the secondary guard (#13875).
//!
//! Why: the guard names a secondary user in the hook's added context, never in
//! the prompt, so a reader of the prompt alone takes the message for the
//! owner's.
//! What: three traces of a guarded turn. [`recorded`]: the guard's
//! `pending.json` (staged, read when the prompt arrives) or `current.json`
//! (live, read at Stop) is there, or cannot be ruled out; [`staged_for`] says
//! whether a staged request is for this prompt (#13879). [`marks`]: a
//! transcript line is a prompt hook's context that says so. [`Guarded`]: the
//! prompt lines of a transcript such a context belongs to. A trace that is
//! malformed or unreadable counts: the sender is then not the owner.
//! Test: `tests/secondary_not_owner.rs`, `tests/secondary_staged_match.rs`.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use super::fsio::{decode, read_text};
use crate::hooks::pending_dedupe::SECONDARY_USER;
use crate::pyjson_load::{PyValue, loads};
use crate::pystr::{collapse_space, lstrip};
use crate::pyval::get;
use crate::self_ctx::truthy;

/// The guard's file for a request staged for the next prompt.
pub(crate) const STAGED: &str = "pending.json";
/// The guard's file for the request the current turn answers.
pub(crate) const LIVE: &str = "current.json";
/// How [`GUARDED_LINE`] starts.
const GUARDED_TURN: &str = "GUARDED TURN:";
/// The context line of a prompt that reads as the owner's while a request is
/// staged. The guard adds no marker when it cannot promote the request, so
/// this line is then the transcript's only trace. Same text as the bundled
/// `pending_hook_dedupe.py`.
pub(crate) const GUARDED_LINE: &str = "GUARDED TURN: a secondary user's request is staged for this prompt (pending.json in the users directory), so it does not count as the owner's.";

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

/// `users_dir()`: `var` (a set `SECONDARY_USERS_DIR`), else
/// `<checkout>/local/users`; `None` when neither names one.
pub(crate) fn users_dir(var: Option<&str>, checkout: Option<&Path>) -> Option<PathBuf> {
    match var {
        Some(v) => Some(pathlib(v)),
        None => checkout.map(|c| c.join("local").join("users")),
    }
}

/// Why: the prompt hook runs before the guard promotes a request, and the Stop
/// hook after it, so each asks for its own file ([`STAGED`], [`LIVE`]).
/// What: `false` only when the users directory has no entry `file`. Any other
/// answer, an error or an unreadable entry included, is `true`.
/// Test: `a_guarded_prompt_gives_no_owner_signal_and_acks_nothing`,
/// `either_trace_of_a_guarded_request_is_enough_at_stop`.
pub(crate) fn recorded(file: &str, checkout: &Path, env: &dyn Fn(&str) -> Option<String>) -> bool {
    dir_of(checkout, env).is_none_or(|d| {
        !matches!(std::fs::symlink_metadata(d.join(file)), Err(e) if e.kind() == ErrorKind::NotFound)
    })
}

fn dir_of(checkout: &Path, env: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let var = env("SECONDARY_USERS_DIR").filter(|v| !v.is_empty());
    users_dir(var.as_deref(), Some(checkout))
}

/// The prompt text of a hook's stdin; `None` when it holds none.
pub(crate) fn prompt_of(stdin: &[u8]) -> Option<String> {
    match get(&loads(&decode(stdin).ok()?).ok()?, "prompt") {
        Some(PyValue::Str(p)) => Some(p.clone()),
        _ => None,
    }
}

/// Whether the hook's prompt is the staged request's, or that cannot be ruled
/// out: [`recorded`] for [`STAGED`], then [`staged_for`].
pub(crate) fn staged_here(
    stdin: &[u8],
    checkout: &Path,
    env: &dyn Fn(&str) -> Option<String>,
) -> bool {
    recorded(STAGED, checkout, env)
        && dir_of(checkout, env)
            .is_none_or(|d| staged_for(&d.join(STAGED), prompt_of(stdin).as_deref()))
}

/// Why: #13879: the prompt that came first took the request, whoever sent it.
/// Both prompt hooks ask here, so they agree on whose prompt it is.
/// What: `false` only when the request in `pending` is for another prompt: a
/// complete record as `begin` writes it, and a prompt that is neither its
/// text (whitespace runs read as one space) nor marked with its id. Anything
/// unreadable, malformed or missing is `true`. A request has no age limit: it
/// holds back nothing but its own prompt. A prompt with another marker is
/// `false` here; its readers see the marker ([`marked`]).
/// Test: `an_owner_prompt_before_the_staged_one_is_the_owners`,
/// `the_staged_prompt_is_guarded_whatever_came_first`,
/// `a_marker_takes_only_its_own_request`,
/// `an_undeterminable_match_is_never_the_owners`.
pub(crate) fn staged_for(pending: &Path, prompt: Option<&str>) -> bool {
    let Some(prompt) = prompt else {
        return true;
    };
    let request = read_text(pending)
        .ok()
        .and_then(|t| loads(&t).ok())
        .and_then(|doc| request_of(&doc));
    // #13879: another secondary user's marker takes no request but its own.
    request.is_none_or(|(id, text)| {
        marker_id(prompt) == Some(id.as_str()) || text == collapse_space(prompt)
    })
}

/// The id in a prompt's marker, `[SECONDARY USER <name> via <channel> req <id>]`
/// on one line; `None` without one.
fn marker_id(prompt: &str) -> Option<&str> {
    let (marker, _) = lstrip(prompt)
        .strip_prefix(SECONDARY_USER)?
        .split_once(']')?;
    let (_, id) = marker.rsplit_once(" req ")?;
    (!id.is_empty() && !marker.contains('\n')).then_some(id)
}

/// The id and collapsed text of a record as `begin` writes it; `None` for any other.
fn request_of(doc: &PyValue) -> Option<(String, String)> {
    let field = |k: &str| match get(doc, k) {
        Some(PyValue::Str(v)) => Some(v.as_str()),
        _ => None,
    };
    let id = field("request_id")?.to_owned();
    for k in ["user", "channel", "space"] {
        field(k)?;
    }
    let received = field("received")?;
    let shape = "dddd-dd-ddTdd:dd:ddZ";
    let stamp = received.len() == shape.len()
        && received.bytes().zip(shape.bytes()).all(|(b, s)| match s {
            b'd' => b.is_ascii_digit(),
            _ => b == s,
        });
    let text = collapse_space(field("text")?);
    (stamp && !text.is_empty()).then_some((id, text))
}

/// Whether `text` starts, after whitespace, with the secondary user's marker.
pub(crate) fn marked(text: &str) -> bool {
    lstrip(text).starts_with(SECONDARY_USER)
}

/// Whether a line of any string in `v` starts with the marker or [`GUARDED_TURN`].
fn says_guarded(v: &Value) -> bool {
    match v {
        Value::String(s) => s
            .lines()
            .any(|l| marked(l) || lstrip(l).starts_with(GUARDED_TURN)),
        Value::Array(a) => a.iter().any(says_guarded),
        Value::Object(o) => o.values().any(says_guarded),
        _ => false,
    }
}

/// Whether a transcript line is a UserPromptSubmit hook's output.
fn prompt_hook(line: &Value) -> bool {
    line["attachment"]["hookEvent"].as_str() == Some("UserPromptSubmit")
}

/// Why: at Stop the transcript is the one trace of a request the guard could
/// not promote.
/// What: a UserPromptSubmit hook's output with a line that starts with the
/// marker or [`GUARDED_TURN`].
/// Test: `a_guarded_turn_is_recorded_as_no_owner_turn`,
/// `either_trace_of_a_guarded_request_is_enough_at_stop`.
pub(crate) fn marks(line: &Value) -> bool {
    prompt_hook(line) && says_guarded(&line["attachment"]["content"])
}

/// Whether the raw bytes hold the marker or [`GUARDED_TURN`] anywhere.
fn mentions(raw: &[u8]) -> bool {
    raw.iter().enumerate().any(|(i, b)| match b {
        b'[' => raw[i..].starts_with(SECONDARY_USER.as_bytes()),
        b'G' => raw[i..].starts_with(GUARDED_TURN.as_bytes()),
        _ => false,
    })
}

/// What a transcript line is to [`Guarded::scan`].
enum Kind {
    /// A typed prompt.
    Typed,
    /// A queued command.
    Queued,
    /// The assistant, or a tool's result: the turn before ends here.
    Reply,
    /// A prompt hook's output.
    Hook,
    Other,
}

fn kind(line: &Value) -> Kind {
    if truthy(&line["isSidechain"]) {
        return Kind::Other;
    }
    match line["type"].as_str() {
        Some("assistant") => Kind::Reply,
        Some("attachment") if line["attachment"]["type"] == "queued_command" => Kind::Queued,
        Some("attachment") if prompt_hook(line) => Kind::Hook,
        Some("user") if truthy(&line["isMeta"]) => Kind::Other,
        Some("user") => {
            let tool = line["message"]["content"]
                .as_array()
                .is_some_and(|b| b.iter().any(|b| b["type"] == "tool_result"));
            if tool { Kind::Reply } else { Kind::Typed }
        }
        _ => Kind::Other,
    }
}

/// The prompt lines of one transcript that the secondary guard brought in.
#[derive(Debug, Default)]
pub(crate) struct Guarded(Vec<Map<String, Value>>);

impl Guarded {
    /// Why: a prompt line carries no marker; the hook's context after it does.
    /// What: for each line that [`marks`], or that names the marker and is not
    /// JSON (a torn record), the nearest prompt before it, back to the last
    /// reply. Queued commands with no hook output between them are all taken:
    /// the context does not say which one it belongs to.
    /// Test: `a_secondary_users_message_is_not_a_verified_source`,
    /// `an_owner_turn_is_still_the_owners_on_every_citation_path`.
    pub(crate) fn scan(transcript: &[u8]) -> Self {
        let mut out = Vec::new();
        if !mentions(transcript) {
            return Self(out);
        }
        let lines: Vec<&[u8]> = transcript.split(|b| *b == b'\n').collect();
        let parse = |raw: &[u8]| serde_json::from_slice::<Value>(raw);
        for (i, raw) in lines.iter().copied().enumerate() {
            if !mentions(raw) || parse(raw).is_ok_and(|v| !marks(&v)) {
                continue;
            }
            let mut queued = false;
            for before in lines[..i].iter().copied().rev() {
                let Ok(line) = parse(before) else {
                    continue;
                };
                match (kind(&line), line) {
                    (Kind::Queued, Value::Object(d)) => {
                        queued = true;
                        out.push(d);
                    }
                    (Kind::Typed, Value::Object(d)) => {
                        if !queued {
                            out.push(d);
                        }
                        break;
                    }
                    (Kind::Reply, _) => break,
                    (Kind::Hook, _) if queued => break,
                    _ => {}
                }
            }
        }
        Self(out)
    }

    /// Whether `line` is one of them.
    pub(crate) fn has(&self, line: &Map<String, Value>) -> bool {
        self.0.iter().any(|d| d == line)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pathlib_normalises_like_python() {
        assert_eq!(pathlib("a//b/./c/"), PathBuf::from("a/b/c"));
        assert_eq!(pathlib("//x/"), PathBuf::from("//x"));
        assert_eq!(pathlib("///x"), PathBuf::from("/x"));
    }
}
