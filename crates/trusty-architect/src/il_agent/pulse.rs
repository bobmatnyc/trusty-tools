//! `task_tag.parse_pulse` and `shlex.quote`, as `il_agent.py` uses them (#12028 P1f).
//!
//! Why: `il_agent.py handback` derives a strict `Task:` pulse line and keeps it
//! only when `task_tag.parse_pulse` accepts it; `dispatch` prints a shell line
//! built with `shlex.quote`. The grammar is `tasks::track::tag_pulse` (#12293).
//! What: [`pulse_ok`] (`parse_pulse(text)[0] == "ok"`: the last non-empty line
//! matches `STRICT_RE`) and [`shell_quote`].
//! Test: `pulse_ok_follows_the_strict_grammar`, `shell_quote_matches_shlex`.

use crate::tasks::track::tag_pulse::{self, Parsed};

/// The groups `STRICT_RE` captures after the id: `done`, `est`,
/// `remaining` (in that order) and `pct`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PulseFields {
    /// `done`, `est`, `remaining`.
    pub fields: [Option<String>; 3],
    /// `min(100, int(pct))`.
    pub pct: Option<i64>,
}

/// A strict pulse line: the task id (`il` or `dash` group) and its fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pulse {
    /// The id, without the `@MMDD` stamp.
    pub id: String,
    /// The groups after the id.
    pub groups: PulseFields,
}

/// `task_tag.parse_pulse(text)` when it answers `ok`: the parsed tag.
// #12292: the tasks slice reads the id, `done` and `pct` of a hand-back.
pub fn parse_pulse(text: &str) -> Option<Pulse> {
    // #12293: one strict grammar, shared with `tasks::track::tag_pulse`.
    match tag_pulse::parse_pulse(text) {
        Parsed::Ok(p) => Some(Pulse {
            id: p.id,
            groups: PulseFields {
                fields: [p.done, p.est, p.remaining],
                pct: p.pct,
            },
        }),
        Parsed::None | Parsed::Reject(_) => None,
    }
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
