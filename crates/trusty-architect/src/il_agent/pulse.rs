//! `task_tag.parse_pulse` and `shlex.quote`, as `il_agent.py` uses them (#12028 P1f).
//!
//! Why: `il_agent.py handback` derives a strict `Task:` pulse line and keeps it
//! only when `task_tag.parse_pulse` accepts it; `dispatch` prints a shell line
//! built with `shlex.quote`. The crate has no regex engine, so both are hand
//! matchers.
//! What: [`pulse_ok`] (`parse_pulse(text)[0] == "ok"`: the last non-empty line
//! matches `STRICT_RE`) and [`shell_quote`].
//! Test: `pulse_ok_follows_the_strict_grammar`, `shell_quote_matches_shlex`.

use crate::pystr::{is_digit, rstrip, splitlines, strip};

/// `[0-9a-km-np-z]`: a base-34 id digit.
fn id_digit(c: char) -> bool {
    c.is_ascii_digit() || (c.is_ascii_lowercase() && c != 'l' && c != 'o')
}

/// `[a-z][a-z0-9]{1,7}-T[0-9a-km-np-z]{2}@\d{4}` at the start of `t`: its length.
fn il_id(t: &[char]) -> Option<usize> {
    let code = t
        .iter()
        .take_while(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        .count();
    let ok = t.first().is_some_and(char::is_ascii_lowercase)
        && (2..=8).contains(&code)
        && t.get(code) == Some(&'-')
        && t.get(code + 1) == Some(&'T')
        && t.get(code + 2..code + 4)
            .is_some_and(|p| p.iter().all(|c| id_digit(*c)))
        && t.get(code + 4) == Some(&'@')
        && t.get(code + 5..code + 9)
            .is_some_and(|p| p.iter().all(|c| is_digit(*c)));
    ok.then_some(code + 9)
}

const FIELDS: [(&str, usize); 3] = [("done", 200), ("est", 60), ("remaining", 200)];

/// The groups `STRICT_RE` captures after the id: `done`, `est`,
/// `remaining` (by `FIELDS` index) and `pct`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PulseFields {
    /// `done`, `est`, `remaining`.
    pub fields: [Option<String>; 3],
    /// `min(100, int(pct))`.
    pub pct: Option<i64>,
}

/// The optional ` | key: value` groups of `STRICT_RE` from group `from`, then
/// `$`: the captured groups, or `None` when the tail does not match.
fn tail(t: &[char], from: usize) -> Option<PulseFields> {
    if t.is_empty() {
        return Some(PulseFields::default());
    }
    let starts = |s: &str| {
        let p: Vec<char> = s.chars().collect();
        t.starts_with(&p).then_some(p.len())
    };
    for (i, (name, max)) in FIELDS.iter().enumerate().skip(from) {
        let Some(at) = starts(&format!(" | {name}: ")) else {
            continue;
        };
        let run = t[at..]
            .iter()
            .take_while(|c| **c != '|' && **c != '\n')
            .count();
        // Lazy `{1,max}?`: the shortest value the rest accepts.
        for n in 1..=run.min(*max) {
            if let Some(mut g) = tail(&t[at + n..], i + 1) {
                g.fields[i] = Some(t[at..at + n].iter().collect());
                return Some(g);
            }
        }
    }
    let at = starts(" | pct: ")?;
    let digits = t[at..].iter().take_while(|c| is_digit(**c)).count();
    let rest = &t[at + digits.min(3)..];
    ((1..=3).contains(&digits) && (rest.is_empty() || rest == ['%'])).then(|| PulseFields {
        fields: Default::default(),
        pct: Some(
            t[at..at + digits]
                .iter()
                .filter_map(|c| c.to_digit(10))
                .fold(0_i64, |a, d| a * 10 + i64::from(d))
                .min(100),
        ),
    })
}

/// A strict pulse line: the task id (`il` or `dash` group) and its fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pulse {
    /// The id, without the `@MMDD` stamp.
    pub id: String,
    /// The groups after the id.
    pub groups: PulseFields,
}

/// `STRICT_RE.match(line)`: the id and groups.
fn strict(line: &str) -> Option<Pulse> {
    let t: Vec<char> = line.chars().collect();
    let body = t.strip_prefix(&['T', 'a', 's', 'k', ':', ' '])?;
    if let Some(n) = il_id(body)
        && let Some(groups) = tail(&body[n..], 0)
    {
        return Some(Pulse {
            id: body[..n - 5].iter().collect(),
            groups,
        });
    }
    // `T[0-9a-km-np-z]{2,4}`, greedy, then backtracking.
    let run = body.iter().skip(1).take_while(|c| id_digit(**c)).count();
    if body.first() != Some(&'T') {
        return None;
    }
    (2..=run.min(4)).rev().find_map(|n| {
        tail(&body[1 + n..], 0).map(|groups| Pulse {
            id: body[..1 + n].iter().collect(),
            groups,
        })
    })
}

/// `task_tag.parse_pulse(text)` when it answers `ok`: the parsed tag.
// #12292: the tasks slice reads the id, `done` and `pct` of a hand-back.
pub fn parse_pulse(text: &str) -> Option<Pulse> {
    let lines: Vec<&str> = splitlines(text)
        .into_iter()
        .filter(|l| !strip(l).is_empty())
        .map(rstrip)
        .collect();
    lines
        .last()
        .filter(|last| last.starts_with("Task:"))
        .and_then(|last| strict(last))
}

/// `task_tag.parse_pulse(text)[0] == "ok"`.
pub fn pulse_ok(text: &str) -> bool {
    parse_pulse(text).is_some()
}

/// `shlex.quote(s)`.
pub fn shell_quote(s: &str) -> String {
    if s.is_empty() {
        return "''".to_owned();
    }
    let safe = s
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c));
    if safe {
        s.to_owned()
    } else {
        format!("'{}'", s.replace('\'', "'\"'\"'"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pulse_ok_follows_the_strict_grammar() {
        assert!(pulse_ok("Task: qx-T01@1115 | done: x | pct: 40"));
        assert!(pulse_ok(
            "Task: qx-T01@1115 | done: a b | est: 1h | remaining: r | pct: 100%"
        ));
        assert!(pulse_ok("Task: T93"));
        assert!(!pulse_ok("Task: qx-T01 | done: x | pct: 4"));
        assert!(!pulse_ok("Task: qx-T01@1115 | done:  | pct: 4"));
        assert!(!pulse_ok("Task: qx-T01@1115 | pct: 1000"));
        assert!(!pulse_ok(&format!(
            "Task: qx-T01@1115 | done: {} | pct: 4",
            "x".repeat(201)
        )));
        assert!(!pulse_ok("Task: qx-Tl1@1115 | pct: 4"));
        assert!(!pulse_ok(""));
    }

    #[test]
    fn parse_pulse_captures_id_done_and_pct() {
        let p = parse_pulse("x\nTask: qx-T01@1115 | done: a | b | pct: 140%");
        assert_eq!(p, None, "a `|` inside done breaks the grammar");
        let p = parse_pulse("intro\nTask: qx-T01@1115 | done: shipped it | pct: 140%  ");
        let p = p.expect("strict line");
        assert_eq!(p.id, "qx-T01");
        assert_eq!(p.groups.fields[0].as_deref(), Some("shipped it"));
        assert_eq!(p.groups.pct, Some(100));
        let d = parse_pulse("Task: T93a | est: 1h").expect("dash id");
        assert_eq!(
            (d.id.as_str(), d.groups.fields[1].as_deref(), d.groups.pct),
            ("T93a", Some("1h"), None)
        );
    }

    #[test]
    fn shell_quote_matches_shlex() {
        assert_eq!(shell_quote(""), "''");
        assert_eq!(shell_quote("qx-T01@1115"), "qx-T01@1115");
        assert_eq!(shell_quote("R02-a sha=abc"), "'R02-a sha=abc'");
        assert_eq!(shell_quote("it's"), "'it'\"'\"'s'");
    }
}
