//! `task_tag.py`'s strict pulse tag: `parse_pulse`, `has_task` and
//! `strip_tags` (`STRICT_RE`, `TAGLINE_RE`).
//!
//! Why: a hand-back reports its task on the last non-empty line, and a
//! malformed tag must be counted and kept, never dropped; `task_pulse`
//! applies what this parses.
//! What: [`parse_pulse`] (`none`, `reject` with the reason, or the
//! [`Pulse`] fields), [`has_task`] (a loose `Task: <id>` anywhere) and
//! [`strip_tags`] (the text without its pure tag lines). Each regex is a
//! hand matcher (the crate has no regex engine, #9171 A1) over the id
//! grammar of [`super::tag`].
//! Not ported: the structured `il` block (`parse_block`, `parse_handback`),
//! which needs the dashboard mask's token shapes (#12293 remainder).
//! Test: `tag_pulse_matches_python`.
// #12293: W3d2, the task_tag remainder.

use super::tag::{b34, find_tasks, four_digits, il_len};
use crate::pystr::{digit_value, is_digit, lstrip, rstrip, splitlines, strip};

/// `task_tag.GRAMMAR`.
pub const GRAMMAR: &str =
    "Task: <id>@<MMDD> | done: <text> | est: <text> | remaining: <text> | pct: <n>";

/// One accepted strict tag (`parse_pulse`'s `tag` dict).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Pulse {
    /// `il` or `dash`.
    pub kind: &'static str,
    /// The task id.
    pub id: String,
    /// `MMDD` of an IL id; `None` for a dashboard id.
    pub stamp: Option<String>,
    /// `done:` text.
    pub done: Option<String>,
    /// `est:` text.
    pub est: Option<String>,
    /// `remaining:` text.
    pub remaining: Option<String>,
    /// `pct:`, capped at 100.
    pub pct: Option<i64>,
    /// The tag line.
    pub line: String,
}

/// `parse_pulse`'s three answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Parsed {
    /// No tag.
    None,
    /// A malformed or misplaced tag, with the reason.
    Reject(String),
    /// An accepted tag.
    Ok(Pulse),
}

/// `True` when `text` holds a loose `Task: <id>` token.
pub fn has_task(text: &str) -> bool {
    !find_tasks(text).is_empty()
}

/// `T` and 2-4 base-34 digits at `t[i..]`, followed by `ok(end)`: the end.
fn dash_at(t: &[char], i: usize, ok: impl Fn(usize) -> bool) -> Option<usize> {
    if t.get(i) != Some(&'T') {
        return None;
    }
    let run = t[i + 1..].iter().take_while(|c| b34(**c)).count();
    (2..=run.min(4)).rev().map(|n| i + 1 + n).find(|e| ok(*e))
}

/// One `(?: \| <key>: (?P<v>[^|\n]{1,max}?))?` field at `t[i..]`:
/// `(value, end)`; the value runs to the space before the next `|`.
fn field(t: &[char], i: usize, key: &str, max: usize) -> Option<(String, usize)> {
    let head: Vec<char> = format!(" | {key}: ").chars().collect();
    if !t[i..].starts_with(&head) {
        return None;
    }
    let s = i + head.len();
    let end = match t[s..].iter().position(|c| *c == '|' || *c == '\n') {
        None => t.len(),
        Some(p) if t[s + p] == '|' && p >= 2 && t[s + p - 1] == ' ' => s + p - 1,
        Some(_) => return None,
    };
    let n = end - s;
    ((1..=max).contains(&n)).then(|| (t[s..end].iter().collect(), end))
}

/// `STRICT_RE.match(last)` on a line with no trailing whitespace.
fn strict(last: &str) -> Option<Pulse> {
    const HEAD: [char; 6] = ['T', 'a', 's', 'k', ':', ' '];
    let t: Vec<char> = last.chars().collect();
    if !t.starts_with(&HEAD) {
        return None;
    }
    let mut p = Pulse {
        line: last.to_owned(),
        ..Pulse::default()
    };
    // The id alternatives; the fields after the id decide which one holds.
    let mut starts = Vec::new();
    if let Some(n) = il_len(&t, 6)
        && t.get(6 + n) == Some(&'@')
        && four_digits(&t, 7 + n)
    {
        starts.push((
            "il",
            6 + n,
            Some(t[7 + n..11 + n].iter().collect::<String>()),
        ));
    }
    if let Some(e) = dash_at(&t, 6, |e| fields(&t, e).is_some()) {
        starts.push(("dash", e, None));
    }
    let (kind, e, stamp) = starts
        .into_iter()
        .find(|(k, e, _)| fields(&t, if *k == "il" { e + 5 } else { *e }).is_some())?;
    let after = if kind == "il" { e + 5 } else { e };
    let f = fields(&t, after)?;
    p.kind = kind;
    p.id = t[6..e].iter().collect();
    p.stamp = stamp;
    (p.done, p.est, p.remaining, p.pct) = f;
    Some(p)
}

type Fields = (Option<String>, Option<String>, Option<String>, Option<i64>);

/// The optional fields in order, then the end of the line.
fn fields(t: &[char], mut i: usize) -> Option<Fields> {
    let mut out: Fields = (None, None, None, None);
    if let Some((v, e)) = field(t, i, "done", 200) {
        (out.0, i) = (Some(v), e);
    }
    if let Some((v, e)) = field(t, i, "est", 60) {
        (out.1, i) = (Some(v), e);
    }
    if let Some((v, e)) = field(t, i, "remaining", 200) {
        (out.2, i) = (Some(v), e);
    }
    let head: Vec<char> = " | pct: ".chars().collect();
    if t[i..].starts_with(&head) {
        let s = i + head.len();
        let d = t[s..].iter().take_while(|c| is_digit(**c)).count();
        let rest = &t[s + d..];
        if (1..=3).contains(&d) && (rest.is_empty() || rest == ['%']) {
            let n = t[s..s + d]
                .iter()
                .filter_map(|c| digit_value(*c))
                .fold(0i64, |a, v| a * 10 + i64::from(v));
            out.3 = Some(n.min(100));
            return Some(out);
        }
    }
    (i == t.len()).then_some(out)
}

/// Why: a hand-back's task report is one strict line, and a malformed one
/// is kept as a reject, never dropped.
/// What: `parse_pulse(text)`: the last non-empty line (right-stripped) must
/// match the grammar; a `Task:` line with a pipe earlier in the text is
/// `tag is not the last line`.
/// Test: `tag_pulse_matches_python`.
pub fn parse_pulse(text: &str) -> Parsed {
    let lines: Vec<&str> = splitlines(text)
        .into_iter()
        .filter(|l| !strip(l).is_empty())
        .map(rstrip)
        .collect();
    let Some(last) = lines.last() else {
        return Parsed::None;
    };
    if !last.starts_with("Task:") {
        if lines
            .iter()
            .any(|l| lstrip(l).starts_with("Task:") && l.contains('|'))
        {
            return Parsed::Reject("tag is not the last line".to_owned());
        }
        return Parsed::None;
    }
    match strict(last) {
        Some(p) => Parsed::Ok(p),
        None => Parsed::Reject(format!("malformed tag (grammar: {GRAMMAR})")),
    }
}

/// `[ \t]*` from `i`.
fn blanks(t: &[char], i: usize) -> usize {
    i + t[i..]
        .iter()
        .take_while(|c| **c == ' ' || **c == '\t')
        .count()
}

/// `(?:[ \t]*\|[ \t]*[a-z]+:[^|\n]*)*[ \t]*$` from `i`.
fn tag_fields(t: &[char], mut i: usize) -> bool {
    loop {
        let j = blanks(t, i);
        if j == t.len() {
            return true;
        }
        if t[j] != '|' {
            return false;
        }
        let k = blanks(t, j + 1);
        let w = t[k..].iter().take_while(|c| c.is_ascii_lowercase()).count();
        if w == 0 || t.get(k + w) != Some(&':') {
            return false;
        }
        i = k
            + w
            + 1
            + t[k + w + 1..]
                .iter()
                .take_while(|c| **c != '|' && **c != '\n')
                .count();
    }
}

/// `TAGLINE_RE.match(line)` on a stripped line.
fn is_tag_line(line: &str) -> bool {
    let t: Vec<char> = line.chars().collect();
    if !t.starts_with(&['T', 'a', 's', 'k', ':']) {
        return false;
    }
    let j = blanks(&t, 5);
    if let Some(n) = il_len(&t, j) {
        let e = j + n;
        if t.get(e) == Some(&'@') && four_digits(&t, e + 1) && tag_fields(&t, e + 5) {
            return true;
        }
        if tag_fields(&t, e) {
            return true;
        }
    }
    dash_at(&t, j, |e| tag_fields(&t, e)).is_some()
}

/// `strip_tags(text)`: the lines that are not pure tag lines, joined by `\n`.
pub fn strip_tags(text: &str) -> String {
    splitlines(text)
        .into_iter()
        .filter(|l| !is_tag_line(strip(l)))
        .collect::<Vec<_>>()
        .join("\n")
}
