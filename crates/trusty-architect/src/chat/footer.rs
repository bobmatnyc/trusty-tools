//! `chat_md.strip_footer`: the one `chat_md.py` function the conversation
//! data model needs.
//!
//! Why: `chat_turns.ConvTail` stores a turn's reply without the dashboard
//! footer older Stop hooks forced onto it, so the stored reply (and its
//! block ids) never carry it. The rest of `chat_md.py` renders markdown for
//! display and waits for the rendering decision.
//! What: [`strip_footer`] cuts the trailing `Dashboard: local...` and
//! `Open questions: N.` lines and the blank lines before them.
//! Test: `chat_turns_match_python` (via the ingested replies).

use super::rx::{at, chars};
use crate::pystr::{is_digit, is_space, is_word, rstrip, strip};

fn nonword_lead(c: &[char]) -> usize {
    c.iter().take_while(|x| !is_word(**x)).count()
}

/// `FOOTER`: `^\W{0,4}Dashboard: \[?local`.
fn is_footer(c: &[char]) -> bool {
    let l = nonword_lead(c);
    l <= 4 && at(c, l, "Dashboard: ") && (at(c, l + 11, "local") || at(c, l + 11, "[local"))
}

/// `TALLY`: `^\W{0,4}Open questions:\s*\d+\b[^\n]{0,80}$`.
fn is_tally(c: &[char]) -> bool {
    let l = nonword_lead(c);
    if l > 4 || !at(c, l, "Open questions:") {
        return false;
    }
    let mut j = l + 15;
    while c.get(j).is_some_and(|x| is_space(*x)) {
        j += 1;
    }
    let d = c[j..].iter().take_while(|x| is_digit(**x)).count();
    let e = j + d;
    d > 0
        && c.get(e).is_none_or(|x| !is_word(*x))
        && c[e..].iter().all(|x| *x != '\n')
        && c.len() - e <= 80
}

/// `text` without its trailing dashboard footer and tally lines (and the
/// blank lines before them); a footer line inside the text stays.
pub fn strip_footer(text: &str) -> String {
    let trimmed = rstrip(text);
    let lines: Vec<&str> = trimmed.split('\n').collect();
    let mut cut = lines.len();
    while cut > 0 {
        let s = chars(strip(lines[cut - 1]));
        if !(s.is_empty() || is_footer(&s) || is_tally(&s)) {
            break;
        }
        cut -= 1;
    }
    if cut == lines.len() {
        return trimmed.to_owned();
    }
    rstrip(&lines[..cut].join("\n")).to_owned()
}
