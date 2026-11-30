//! `chat_turns.classify`: where one user turn of a transcript came from.
//!
//! Why: split from [`super::turns`] to keep each file under the line cap.
//! What: [`classify`] and the turn-marker matchers it runs, in the
//! prototype's order (task notification, peer message, Codex/MCP, dashboard
//! post, relay, poll, PM message, resume prompt, scheduled, notice, compact
//! summary, hook feedback, harness tag, system reminder, owner).
//! Test: `chat_turns_match_python`.

use serde_json::Value;

use super::rx::{at, chars, find, free_after, free_before, id36, st};
use super::thread::{attrs, cross_tags, strip_reminders};
use super::{get_str, py_str, truthy};
use crate::pystr::{is_digit, is_space, is_word, strip};

/// `DASH_MARK`: `^\[\S+ chat ([A-Za-z0-9][\w-]{0,31}) \d{1,2}:\d{2}Z(?: re (b<4 id36>))?\]`.
pub(crate) fn dash_mark(c: &[char]) -> Option<(String, Option<String>)> {
    if c.first() != Some(&'[') {
        return None;
    }
    let mut j = 1 + c[1..].iter().take_while(|x| !is_space(**x)).count();
    if j == 1 || !at(c, j, " chat ") {
        return None;
    }
    j += 6;
    let t0 = j;
    if !c.get(j).is_some_and(char::is_ascii_alphanumeric) {
        return None;
    }
    j += 1 + c[j + 1..]
        .iter()
        .take_while(|x| is_word(**x) || **x == '-')
        .count();
    if j - t0 > 32 || c.get(j) != Some(&' ') {
        return None;
    }
    let thread = st(&c[t0..j]);
    j += 1;
    let h = c[j..].iter().take_while(|x| is_digit(**x)).count();
    let clock = (1..=2).contains(&h)
        && c.get(j + h) == Some(&':')
        && c.get(j + h + 1).is_some_and(|x| is_digit(*x))
        && c.get(j + h + 2).is_some_and(|x| is_digit(*x))
        && c.get(j + h + 3) == Some(&'Z');
    if !clock {
        return None;
    }
    j += h + 4;
    if at(c, j, " re b")
        && (5..9).all(|k| c.get(j + k).is_some_and(|x| id36(*x)))
        && c.get(j + 9) == Some(&']')
    {
        return Some((thread, Some(st(&c[j + 4..j + 9]))));
    }
    (c.get(j) == Some(&']')).then_some((thread, None))
}

/// `RELAY_MARK`: `^\[([^\]\n]*\bArchitect) \d{1,2}:\d{2}Z\]` -> group 1.
fn relay_mark(c: &[char]) -> Option<String> {
    if c.first() != Some(&'[') {
        return None;
    }
    let r = 1 + c[1..]
        .iter()
        .take_while(|x| **x != ']' && **x != '\n')
        .count();
    if c.get(r) != Some(&']') {
        return None;
    }
    for hours in [1usize, 2] {
        let Some(t) = r.checked_sub(hours + 5) else {
            continue;
        };
        let ok = c[t] == ' '
            && c[t + 1..t + 1 + hours].iter().all(|x| is_digit(*x))
            && c[t + 1 + hours] == ':'
            && c[t + 2 + hours..t + 4 + hours].iter().all(|x| is_digit(*x))
            && c[t + 4 + hours] == 'Z';
        let a = t.checked_sub(9);
        if let Some(a) =
            a.filter(|a| ok && *a >= 1 && at(c, *a, "Architect") && free_before(c, *a, ""))
        {
            return Some(st(&c[1..a + 9]));
        }
    }
    None
}

/// `CODEX_MARK`: `^\[[^\]\n]*\bCodex\b`.
fn codex_mark(c: &[char]) -> bool {
    let r = 1 + c
        .iter()
        .skip(1)
        .take_while(|x| **x != ']' && **x != '\n')
        .count();
    c.first() == Some(&'[')
        && (1..r).any(|k| at(c, k, "Codex") && free_before(c, k, "") && free_after(c, k + 5, ""))
}

/// `PM_MARK`: `^\[(tm-[\w.-]+)[\s\]/]` -> group 1.
fn pm_mark(c: &[char]) -> Option<String> {
    if !at(c, 0, "[tm-") {
        return None;
    }
    let n = c[4..]
        .iter()
        .take_while(|x| is_word(**x) || ".-".contains(**x))
        .count();
    let next = c
        .get(4 + n)
        .is_some_and(|x| is_space(*x) || *x == ']' || *x == '/');
    (n > 0 && next).then(|| st(&c[1..4 + n]))
}

/// `RESUME`: `^Resume from the (?:[\w-]+ )?Architect (?:IL|handoff)\b`.
fn resume(c: &[char]) -> bool {
    if !at(c, 0, "Resume from the ") {
        return false;
    }
    let tail = |j: usize| {
        at(c, j, "Architect ")
            && [("IL", 2), ("handoff", 7)]
                .iter()
                .any(|(w, n)| at(c, j + 10, w) && free_after(c, j + 10 + n, ""))
    };
    let n = c[16..]
        .iter()
        .take_while(|x| is_word(**x) || **x == '-')
        .count();
    (n > 0 && c.get(16 + n) == Some(&' ') && tail(17 + n)) || tail(16)
}

/// `HARNESS_TAG`: `^<[a-z]+[-_][\w-]*[\s>]`.
fn harness_tag(c: &[char]) -> bool {
    let n = c
        .iter()
        .skip(1)
        .take_while(|x| x.is_ascii_lowercase())
        .count();
    let j = 1 + n;
    if c.first() != Some(&'<') || n == 0 || !matches!(c.get(j), Some('-' | '_')) {
        return false;
    }
    let k = j
        + 1
        + c[j + 1..]
            .iter()
            .take_while(|x| is_word(**x) || **x == '-')
            .count();
    c.get(k).is_some_and(|x| is_space(*x) || *x == '>')
}

/// `COMMAND.search`: `<command-name>\s*(/?[\w:.-]+)` -> group 1.
fn command_name(c: &[char]) -> Option<String> {
    let mut i = 0;
    while let Some(s) = find(c, i, "<command-name>") {
        let mut j = s + 14;
        while c.get(j).is_some_and(|x| is_space(*x)) {
            j += 1;
        }
        let g = j;
        if c.get(j) == Some(&'/') {
            j += 1;
        }
        let n = c[j..]
            .iter()
            .take_while(|x| is_word(**x) || ":.-".contains(**x))
            .count();
        if n > 0 {
            return Some(st(&c[g..j + n]));
        }
        i = s + 1;
    }
    None
}

/// `(source, label, thread)` of one user turn's text. `rec` is the transcript
/// record (or a queued_command attachment); `mid` marks a message absorbed
/// mid-turn: its source is `owner` lower-cased and its label `owner`, the
/// instance's owner name (never a literal in the crate).
pub fn classify(
    text: &str,
    rec: &Value,
    mid: bool,
    owner: &str,
) -> (String, String, Option<String>) {
    let r = |s: &str, l: &str| (s.to_owned(), l.to_owned(), None);
    let origin = rec.get("origin").filter(|o| o.is_object());
    let kind = origin
        .and_then(|o| o.get("kind"))
        .filter(|v| truthy(Some(v)))
        .or_else(|| rec.get("commandMode").filter(|v| truthy(Some(v))))
        .map(py_str)
        .unwrap_or_default();
    let stripped = strip_reminders(text);
    let body = strip(&stripped);
    let c = chars(body);
    if body.contains("<task-notification>") || kind == "task-notification" {
        return r("system", "task notification");
    }
    if body.contains("<cross-session-message") || kind == "peer" {
        let a = cross_tags(body)
            .into_iter()
            .next()
            .map(|(a, _)| attrs(&a))
            .unwrap_or_default();
        let from = a
            .get("from-name")
            .filter(|s| !s.is_empty())
            .map_or("another session", String::as_str);
        return r("system", &format!("message from {from}"));
    }
    if body.contains("[OUTSIDE MCP") {
        return r("codex", "Codex/MCP");
    }
    if let Some((thread, _)) = dash_mark(&c) {
        return ("dashboard".to_owned(), "dashboard".to_owned(), Some(thread));
    }
    if let Some(who) = relay_mark(&c) {
        return r("relay", &who);
    }
    if codex_mark(&c) {
        return r("codex", "Codex/MCP");
    }
    if body.starts_with("[poll ") {
        return r("system", "poll");
    }
    if let Some(pm) = pm_mark(&c) {
        return r("system", &format!("message from {pm}"));
    }
    if resume(&c) {
        return r("system", "resume prompt");
    }
    if get_str(rec, "turnOrigin") == Some("scheduled") || truthy(rec.get("wakeupSource")) {
        return r("system", "scheduled");
    }
    if get_str(rec, "turnOrigin") == Some("system") {
        return r("system", "notice");
    }
    if truthy(rec.get("isCompactSummary")) {
        return r("system", "compact summary");
    }
    if ["Stop hook feedback", "PreToolUse", "PostToolUse"]
        .iter()
        .any(|p| body.starts_with(p))
    {
        return r("system", "hook feedback");
    }
    if harness_tag(&c) {
        return match command_name(&c) {
            Some(cmd) => r("system", &format!("command {cmd}")),
            None => r("system", "harness"),
        };
    }
    if body.is_empty() {
        return r("system", "system reminder");
    }
    if mid {
        // #12280: the source is the configured owner name lower-cased, never a literal.
        return r(&owner.to_lowercase(), owner);
    }
    if truthy(rec.get("queueSkipSlashCommands")) {
        r("app", "app")
    } else {
        r("terminal", "terminal")
    }
}
