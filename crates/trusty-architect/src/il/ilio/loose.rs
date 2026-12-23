//! `remind:` values in the loose form, and an over-long note fitted (#12294, freeze 2b2096bf06).
//!
//! Why: a session writes `remind: 2026-12-10 check the build` more often than the
//! strict `<task> at=<ts> [every=14d] "note"`, and a note over 160 characters
//! failed the whole block. `ilio.py` now rewrites both before any check runs.
//! What: [`loose_remind`] (`ilio.loose_remind`) and [`fit_remind`]
//! (`ilio.fit_remind`); [`super::parse_block`] passes every `remind:` row
//! through [`loose_remind`].
//! Test: `check_matches_python_on_more_blocks` (the `remind_loose_*` and
//! `remind_long_note` cases), `loose_remind_rewrites_to_the_strict_form`.

use super::check::parse_remind;
use super::idre::ids_in;
use crate::il::fit::fit_text;
use crate::il::remind::NOTE_MAX;
use crate::pystr::{collapse_space, is_digit, is_space, strip};

/// `fit_remind`: a strict `remind:` value with its note cut to [`NOTE_MAX`] by
/// [`fit_text`]; any other value unchanged.
pub fn fit_remind(v: &str) -> String {
    let Some(m) = parse_remind(v) else {
        return v.to_owned();
    };
    let (note, cut) = fit_text(&m.note, NOTE_MAX);
    if !cut {
        return v.to_owned();
    }
    // `v[:m.start("note")]`: the note is the last quoted run, so the head is all but it and its closing quote.
    let head = v.chars().count() - m.note.chars().count() - 1;
    let mut out: String = v.chars().take(head).collect();
    out.push_str(&note);
    out.push('"');
    out
}

/// `LOOSE_AT.match(s)`: `[at=]YYYY-MM-DD[THH:MM[:SS]Z]` then whitespace or the
/// end; returns the timestamp and the characters matched (trailing whitespace included).
fn loose_at(s: &[char]) -> Option<(String, usize)> {
    let digits = |at: usize, n: usize| {
        s.get(at..at + n)
            .is_some_and(|w| w.iter().all(|c| is_digit(*c)))
    };
    let lit = |at: usize, c: char| s.get(at) == Some(&c);
    let p = if s.starts_with(&['a', 't', '=']) {
        3
    } else {
        0
    };
    let date =
        digits(p, 4) && lit(p + 4, '-') && digits(p + 5, 2) && lit(p + 7, '-') && digits(p + 8, 2);
    if !date {
        return None;
    }
    let mut end = p + 10;
    if lit(end, 'T') && digits(end + 1, 2) && lit(end + 3, ':') && digits(end + 4, 2) {
        let t = end + 6;
        if lit(t, ':') && digits(t + 1, 2) && lit(t + 3, 'Z') {
            end = t + 4;
        } else if lit(t, 'Z') {
            end = t + 1;
        }
    }
    let ws = s[end..].iter().take_while(|c| is_space(**c)).count();
    if ws == 0 && end < s.len() {
        return None;
    }
    Some((s[p..end].iter().collect(), end + ws))
}

/// Why: the loose form is what a session writes; refusing it cost a retry (2b2096bf06).
/// What: `loose_remind`: a strict value under 400 characters goes through
/// [`fit_remind`]; a loose `[<task>] [at=]<ts> [every=14d] <note>` becomes
/// `<task> at=<ts> [every=14d] "note"` (the task defaults to `task_tok`, quotes
/// in the note become `'`, the note is fitted); anything else is returned
/// unchanged, so `remind_problem` explains it.
/// Test: `loose_remind_rewrites_to_the_strict_form`.
pub fn loose_remind(v: &str, task_tok: &str) -> String {
    if parse_remind(v).is_some() && v.chars().count() < 400 {
        return fit_remind(v);
    }
    let mut rest = strip(v).to_owned();
    let mut task = task_tok.to_owned();
    let first: String = rest.chars().take_while(|c| !is_space(*c)).collect();
    if !first.is_empty() {
        let probe: Vec<char> = first.chars().chain([' ']).collect();
        let first_chars: Vec<char> = first.chars().collect();
        if loose_at(&probe).is_none() && !ids_in(&first_chars).is_empty() {
            rest = strip(&rest[first.len()..]).to_owned();
            task = first;
        }
    }
    let chars: Vec<char> = rest.chars().collect();
    let Some((at, used)) = loose_at(&chars) else {
        return v.to_owned();
    };
    if task.is_empty() {
        return v.to_owned();
    }
    let mut rest: String = strip(&chars[used..].iter().collect::<String>()).to_owned();
    let mut every = None;
    if let Some(after) = rest.strip_prefix("every=") {
        let val: String = after.chars().take_while(|c| !is_space(*c)).collect();
        if !val.is_empty() {
            let tail = after[val.len()..].trim_start_matches(is_space).to_owned();
            every = Some(val);
            rest = tail;
        }
    }
    let note = collapse_space(&strip(&rest).trim_matches('"').replace('"', "'"));
    if note.is_empty() {
        return v.to_owned();
    }
    let (note, _) = fit_text(&note, NOTE_MAX);
    match every {
        Some(e) => format!("{task} at={at} every={e} \"{note}\""),
        None => format!("{task} at={at} \"{note}\""),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loose_remind_rewrites_to_the_strict_form() {
        assert_eq!(
            loose_remind("2026-12-10 check the build", "fx-T01@1118"),
            "fx-T01@1118 at=2026-12-10 \"check the build\""
        );
        assert_eq!(
            loose_remind(
                "fx-T02 at=2026-12-10T09:30Z every=7d say \"hi\" there",
                "fx-T01"
            ),
            "fx-T02 at=2026-12-10T09:30Z every=7d \"say 'hi' there\""
        );
        assert_eq!(
            loose_remind("at=2026-12-10T09:30:00Z  ping", "fx-T01"),
            "fx-T01 at=2026-12-10T09:30:00Z \"ping\""
        );
        for unchanged in [
            "oops",
            "2026-12-10T09:30 ping",
            "2026-12-10",
            "tomorrow ping",
        ] {
            assert_eq!(loose_remind(unchanged, "fx-T01"), unchanged, "{unchanged}");
        }
        assert_eq!(loose_remind("2026-12-10 ping", ""), "2026-12-10 ping");
        let long = format!("fx-T01 at=2026-12-01 \"{}\"", "n".repeat(170));
        assert_eq!(
            loose_remind(&long, "fx-T01"),
            format!("fx-T01 at=2026-12-01 \"{}\"", "n".repeat(160))
        );
    }
}
