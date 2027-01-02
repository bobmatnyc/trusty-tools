//! One typed IL message body: the Rust port of the staged `il_event.py` (#14516).
//!
//! Why: a Codex thread knows what a message is from its IL encoding alone (owner
//! ruling, 30 Dec), so a reply goes out as one body of `field: value` lines that
//! both programs check by the same rules and the same shared cases.
//! What: [`check`] is the checker's `check`, the binding to a trusted task
//! included; [`bind`] is the same check for a task the caller has already
//! checked with [`super::wake::check_task_id`], which also admits a dashboard id
//! such as `T93`. [`render`] writes checked fields back, one line each.
//! The first error is the answer; only its code, field and line are the contract.
//! Test: `the_shared_cases_give_the_verdicts_of_the_python_checker`,
//! `a_bound_body_is_rendered_one_field_a_line`, `a_dashboard_task_binds_a_body`.

use crate::pystr::{is_space, lstrip, rstrip, strip};

/// The longest body, in characters: the relay's own limit for one message.
pub(super) const MAX_BODY: usize = 4_000;
/// The longest value after trimming; longer text belongs in a file named by `refs`.
pub(super) const MAX_VALUE: usize = 2_000;

/// Each type and its required fields, in the checker's order: the first missing
/// field is the one reported, and the order of the type names is the pattern's.
const TYPES: [(&str, &[&str]); 9] = [
    ("request", &["need"]),
    ("progress", &["done"]),
    ("blocked", &["need", "owner", "next"]),
    ("decision", &["need"]),
    ("result", &["done"]),
    ("failed", &["error"]),
    ("reference", &["refs"]),
    ("assigned", &["owner"]),
    ("receipt", &["refs"]),
];

/// Every field a body may hold.
const FIELDS: [&str; 12] = [
    "type", "task", "done", "need", "next", "owner", "evidence", "error", "refs", "pct",
    "feedback", "delta",
];

/// Names that belong to the transport, compared lowercased with `-` as `_`.
const TRANSPORT: [&str; 17] = [
    "thread",
    "thread_id",
    "origin",
    "origin_thread",
    "event",
    "event_id",
    "message_id",
    "request_id",
    "source",
    "sender",
    "from",
    "to",
    "reply_to",
    "ack",
    "relay",
    "relay_id",
    "session",
];

/// The fields of one body, in body order.
pub(super) type Fields = Vec<(String, String)>;

/// A refusal as data: a stable code, the field and the 1-based line, when there is one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Refusal {
    pub code: &'static str,
    pub field: Option<String>,
    pub line: Option<usize>,
}

impl Refusal {
    fn new(code: &'static str, field: Option<&str>, line: Option<usize>) -> Self {
        let field = field.map(str::to_owned);
        Self { code, field, line }
    }

    /// `code`, `code (field 'f')`, `code (field 'f', line n)`, for a command's output.
    pub(super) fn describe(&self) -> String {
        match (&self.field, self.line) {
            (Some(f), Some(n)) => format!("{} (field '{f}', line {n})", self.code),
            (Some(f), None) => format!("{} (field '{f}')", self.code),
            (None, Some(n)) => format!("{} (line {n})", self.code),
            (None, None) => self.code.to_owned(),
        }
    }
}

/// What the body is bound to: a task, or new intake without one.
// Only the shared cases bind no task; the sender always names one.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Clone, Copy)]
pub(super) enum Trusted<'a> {
    Task(&'a str),
    Unbound,
}

/// The checker's `check`: the fields, or the first refusal.
// The shared cases run it; the sender binds with [`bind`].
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn check(body: &str, trusted: Trusted<'_>) -> Result<Fields, Refusal> {
    if let Trusted::Task(t) = trusted {
        let t: Vec<char> = t.chars().collect();
        if stamp_end(&t, 0) != Some(t.len()) {
            return Err(Refusal::new("bad_trusted_task", None, None));
        }
    }
    validate(body, trusted)
}

/// [`check`] bound to `task`, which the caller has already checked.
pub(super) fn bind(body: &str, task: &str) -> Result<Fields, Refusal> {
    validate(body, Trusted::Task(task))
}

/// The value of the body's `task` line, when every line of it is a field.
pub(super) fn own_task(body: &str) -> Option<String> {
    let (fields, _) = parse(body).ok()?;
    fields
        .into_iter()
        .find(|(k, _)| k == "task")
        .map(|(_, v)| v)
}

/// The fields as a body: `name: value`, one a line, no line end after the last.
pub(super) fn render(fields: &[(String, String)]) -> String {
    let lines: Vec<String> = fields.iter().map(|(k, v)| format!("{k}: {v}")).collect();
    lines.join("\n")
}

/// An ASCII letter, digit, `_` or `-`.
fn is_name_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_' || ch == '-'
}

/// The end of a task stamp `[A-Za-z0-9_-]+-T[a-z0-9]+@[0-9]{4}` that starts at `i`.
fn stamp_end(c: &[char], i: usize) -> Option<usize> {
    let end = i + c[i.min(c.len())..]
        .iter()
        .take_while(|ch| is_name_char(**ch))
        .count();
    if c.get(end) != Some(&'@') {
        return None;
    }
    let digits = c[end + 1..]
        .iter()
        .take(4)
        .filter(|d| d.is_ascii_digit())
        .count();
    let lower = |ch: &char| ch.is_ascii_lowercase() || ch.is_ascii_digit();
    // `-T` with at least one name character before it and a lowercase run up to `@`.
    let split = (i + 1..end.saturating_sub(2))
        .any(|j| c[j] == '-' && c[j + 1] == 'T' && c[j + 2..end].iter().all(lower));
    (split && digits == 4 && c[end + 1..].len() >= 4).then_some(end + 5)
}

/// No ASCII letter, digit, `_` or `-` at `i`.
fn ends_at(c: &[char], i: usize) -> bool {
    c.get(i).is_none_or(|ch| !is_name_char(*ch))
}

/// `name:` at `i`, then optional white space: the index after it.
fn marker(c: &[char], i: usize, name: &str) -> Option<usize> {
    let n: Vec<char> = name.chars().collect();
    let at = c.get(i..i + n.len())?;
    (at == n.as_slice() && c.get(i + n.len()) == Some(&':')).then(|| {
        let from = i + n.len() + 1;
        from + c[from..].iter().take_while(|ch| is_space(**ch)).count()
    })
}

/// A type head at `i`: `type:`, white space, one of the nine types, and its end.
fn type_head(c: &[char], i: usize) -> bool {
    marker(c, i, "type").is_some_and(|at| {
        TYPES.iter().any(|(t, _)| {
            let t: Vec<char> = t.chars().collect();
            c.get(at..at + t.len()) == Some(t.as_slice()) && ends_at(c, at + t.len())
        })
    })
}

/// Whether a value holds a second typed body; the rule is the checker's README.
fn is_nested(value: &str) -> bool {
    let c: Vec<char> = value.chars().collect();
    let task_head = marker(&c, 0, "task").and_then(|at| stamp_end(&c, at));
    if type_head(&c, 0) || task_head.is_some_and(|end| ends_at(&c, end)) {
        return true;
    }
    let after_space = |i: usize| i > 0 && is_space(c[i - 1]);
    let typed = (1..c.len()).any(|i| after_space(i) && type_head(&c, i));
    let other = (0..c.len()).any(|i| {
        (i == 0 || after_space(i)) && FIELDS[1..].iter().any(|f| marker(&c, i, f).is_some())
    });
    typed && other
}

/// The 1-based line of the byte `at`.
fn line_of(body: &str, at: usize) -> usize {
    body[..at].matches('\n').count() + 1
}

/// Every control character and line break but LF, tab and the CR of a CRLF.
fn check_characters(body: &str) -> Result<(), Refusal> {
    for (at, ch) in body.char_indices() {
        let breaking = ch.is_control() || ch == '\u{2028}' || ch == '\u{2029}';
        let crlf = ch == '\r' && body[at + 1..].starts_with('\n');
        if breaking && ch != '\t' && ch != '\n' && !crlf {
            return Err(Refusal::new(
                "control_character",
                None,
                Some(line_of(body, at)),
            ));
        }
    }
    Ok(())
}

/// A field name: `[A-Za-z][A-Za-z0-9_-]{0,31}`.
fn is_name(key: &str) -> bool {
    let mut c = key.chars();
    c.next().is_some_and(|f| f.is_ascii_alphabetic()) && key.len() <= 32 && c.all(is_name_char)
}

/// The fields and the line of each; the first bad line is refused.
fn parse(body: &str) -> Result<(Fields, Vec<usize>), Refusal> {
    if body.chars().count() > MAX_BODY {
        return Err(Refusal::new("body_too_long", None, None));
    }
    check_characters(body)?;
    let start = lstrip(body);
    if start.is_empty() {
        return Err(Refusal::new("empty_body", None, None));
    }
    let first = line_of(body, body.len() - start.len());
    let (mut fields, mut lines): (Fields, Vec<usize>) = (Vec::new(), Vec::new());
    for (k, line) in rstrip(start).split('\n').enumerate() {
        let number = first + k;
        let at = Some(number);
        if strip(line).is_empty() {
            return Err(Refusal::new("blank_line", None, at));
        }
        let Some((key, value)) = line.split_once(':').filter(|(key, _)| is_name(key)) else {
            return Err(Refusal::new("not_a_field", None, at));
        };
        let refuse = |code| Err(Refusal::new(code, Some(key), at));
        if TRANSPORT.contains(&key.to_ascii_lowercase().replace('-', "_").as_str()) {
            return refuse("transport_field");
        }
        if !FIELDS.contains(&key) {
            return refuse("unknown_field");
        }
        if fields.iter().any(|(k, _)| k == key) {
            return refuse("repeated_field");
        }
        let value = strip(value);
        if value.is_empty() {
            return refuse("empty_field");
        }
        if value.chars().count() > MAX_VALUE {
            return refuse("value_too_long");
        }
        if is_nested(value) {
            return refuse("nested_body");
        }
        fields.push((key.to_owned(), value.to_owned()));
        lines.push(number);
    }
    Ok((fields, lines))
}

/// `pct`: a whole number from 0 to 100, without a leading zero.
fn is_pct(v: &str) -> bool {
    let b = v.as_bytes();
    b.iter().all(u8::is_ascii_digit)
        && match b.len() {
            1 => true,
            2 => b[0] != b'0',
            3 => v == "100",
            _ => false,
        }
}

/// The checks after the parse, in the checker's order.
fn validate(body: &str, trusted: Trusted<'_>) -> Result<Fields, Refusal> {
    let (fields, lines) = parse(body)?;
    let find = |name: &str| fields.iter().position(|(k, _)| k == name);
    let at = |name: &str| find(name).map(|i| lines[i]);
    let value = |name: &str| find(name).map(|i| fields[i].1.as_str());
    let refuse = |code, name: &str| Err(Refusal::new(code, Some(name), at(name)));
    match (trusted, value("task")) {
        (Trusted::Unbound, Some(_)) => return refuse("stamp_on_unbound", "task"),
        (Trusted::Task(_), None) => return refuse("missing_task", "task"),
        (Trusted::Task(t), Some(v)) if v != t => return refuse("wrong_task", "task"),
        _ => {}
    }
    let Some(kind) = value("type") else {
        return refuse("missing_type", "type");
    };
    let Some((_, required)) = TYPES.iter().find(|(t, _)| *t == kind) else {
        return refuse("unknown_type", "type");
    };
    if matches!(trusted, Trusted::Unbound) && kind != "request" {
        return refuse("unbound_type", "type");
    }
    if let Some(name) = required.iter().find(|name| find(name).is_none()) {
        return refuse("missing_field", name);
    }
    if kind == "result" && find("evidence").is_none() && find("refs").is_none() {
        return refuse("missing_proof", "evidence");
    }
    if value("pct").is_some_and(|p| !is_pct(p)) {
        return refuse("bad_pct", "pct");
    }
    if matches!(kind, "result" | "failed") && find("need").is_some() {
        return refuse("need_in_final", "need");
    }
    Ok(fields)
}
