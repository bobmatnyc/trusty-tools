//! `trusty-architect-session posted`: the port of `posted.sh` and its
//! parser `relay-marker.py`, the double-post guard (#12289 W3a-1b).
//!
//! Why: two Architects may hold the same owner question, and a relay reaches
//! the PM seconds after the owner answers. Right before typing, the sender
//! takes a last look at the PM pane for a relay that already answered it.
//! What: [`find_relays`] is `relay-marker.py`'s parser: the submitted relay
//! lines above the input box stamped at or after `since`, less the caller's
//! own. [`relay_marker`] is its command line over a capture's text, and
//! [`posted`] captures `=<session>:` (`-p -J -S -400`) through
//! [`SessionTmux`] and hands the text to it. Exit 0 prints `NONE` (send), 1
//! prints each relay (do not send), 2 could not check (do not send). The verb
//! reads only; it holds no key sender.
//! Departures, each named at its site with `#12289`: a failed capture's
//! message carries tmux's exit code, not its stderr; a capture that is not
//! UTF-8 exits 2 (the script crashes, exit 1); the usage line names the port.
//! Test: `tests/session_posted_brief_parity.rs`.

use super::SessionTmux;
use crate::pystr::{is_digit, is_space, splitlines, strip};
use crate::questions::ExactTarget;
use crate::spec_drift::Outcome;

/// The two marker roles: the Architect's, and the one typed before #9997.
const ROLES: [&str; 2] = ["Architect", "supervisor"];
/// The input box's rule characters.
const RULE: [char; 2] = ['─', '━'];
/// Characters of each relay line printed.
const SHOWN: usize = 160;

/// One relay marker, `[<Name> <role> HH:MMZ]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Marker {
    /// The optional name, as typed (it may end in a space).
    pub name: Option<String>,
    /// `Architect` or `supervisor`.
    pub role: &'static str,
    /// `HH:MM`; the last digit may be `x`.
    pub hm: String,
}

fn out(stdout: String, stderr: String, code: i32) -> Outcome {
    Outcome {
        stdout,
        stderr,
        code,
    }
}

/// `text[:n]` by characters.
fn head(text: &str, n: usize) -> &str {
    text.char_indices().nth(n).map_or(text, |(i, _)| &text[..i])
}

/// The length of the run of `cs[i..]` that satisfies `f`.
fn run_len(cs: &[char], i: usize, f: impl Fn(char) -> bool) -> usize {
    cs.get(i..)
        .map_or(0, |r| r.iter().take_while(|c| f(**c)).count())
}

/// True when `cs` starts with `word`.
fn starts(cs: &[char], word: &str) -> bool {
    let n = word.chars().count();
    cs.len() >= n && cs.iter().zip(word.chars()).all(|(a, b)| *a == b)
}

/// `(Architect|supervisor) \d{2}:\d[\dx]Z\]` at the start of `cs`.
fn marker_tail(cs: &[char]) -> Option<(&'static str, String)> {
    let role = ROLES.into_iter().find(|r| starts(cs, r))?;
    let r = &cs[role.len()..];
    let ok = r.len() >= 8
        && r[0] == ' '
        && is_digit(r[1])
        && is_digit(r[2])
        && r[3] == ':'
        && is_digit(r[4])
        && (is_digit(r[5]) || r[5] == 'x')
        && r[6] == 'Z'
        && r[7] == ']';
    ok.then(|| (role, r[1..6].iter().collect()))
}

/// `MARKER.match(line, pos)` with `cs` starting at `pos`: `\[`, then an
/// optional lazy name `[A-Za-z][A-Za-z -]*?` and a space, then the tail.
fn marker_at(cs: &[char]) -> Option<Marker> {
    if cs.first() != Some(&'[') {
        return None;
    }
    if cs.get(1).is_some_and(char::is_ascii_alphabetic) {
        let mut end = 2;
        loop {
            if cs.get(end) == Some(&' ')
                && let Some((role, hm)) = cs.get(end + 1..).and_then(marker_tail)
            {
                let name = Some(cs[1..end].iter().collect());
                return Some(Marker { name, role, hm });
            }
            match cs.get(end) {
                Some(c) if c.is_ascii_alphabetic() || *c == ' ' || *c == '-' => end += 1,
                _ => break,
            }
        }
    }
    marker_tail(&cs[1..]).map(|(role, hm)| Marker {
        name: None,
        role,
        hm,
    })
}

/// `SUBMITTED.match(line).end()`: the index of the `[` after `❯ ` or
/// `› Message from @<sender>: `, with Python's `\s` between.
fn submitted(cs: &[char]) -> Option<usize> {
    let mut i = match cs.first()? {
        '❯' => 1,
        '›' => {
            let n = run_len(cs, 1, is_space);
            let lead = "Message from @";
            if n == 0 || !starts(&cs[1 + n..], lead) {
                return None;
            }
            let at = 1 + n + lead.chars().count();
            // `\S+:` then `\s+`: the sender's token ends at whitespace, so
            // it must be at least two characters and end with the colon.
            let t = run_len(cs, at, |c| !is_space(c));
            if t < 2 || cs[at + t - 1] != ':' {
                return None;
            }
            at + t
        }
        _ => return None,
    };
    let n = run_len(cs, i, is_space);
    i += n;
    (n > 0 && cs.get(i) == Some(&'[')).then_some(i)
}

/// `relay_marker(line)`: the marker of a submitted relay line.
pub fn relay_line_marker(line: &str) -> Option<Marker> {
    let cs: Vec<char> = line.chars().collect();
    submitted(&cs).and_then(|i| marker_at(&cs[i..]))
}

/// `BOX_TOP_RULE`: `^[─━]{10,}(?:\s.{1,30}[─━]+)?$` on a stripped line.
fn box_top_rule(line: &str) -> bool {
    let cs: Vec<char> = line.chars().collect();
    let r = run_len(&cs, 0, |c| RULE.contains(&c));
    if r < 10 {
        return false;
    }
    let rest = &cs[r..];
    let Some((first, mid)) = rest.split_first() else {
        return true;
    };
    if !is_space(*first) {
        return false;
    }
    // `.{1,30}` then a rule run of `y` characters to the end, `1 <= y <= t`.
    let (len, t) = (
        mid.len(),
        mid.iter().rev().take_while(|c| RULE.contains(c)).count(),
    );
    1usize.max(len.saturating_sub(30)) <= t.min(len.saturating_sub(1))
}

/// `box_start(lines)`: the last `❯` line directly under a rule, else the end.
fn box_start(lines: &[&str]) -> usize {
    (1..lines.len())
        .rev()
        .find(|&i| lines[i].starts_with('❯') && box_top_rule(strip(lines[i - 1])))
        .unwrap_or(lines.len())
}

/// `is_own(match, self_name)`: the marker names the caller.
fn is_own(m: &Marker, self_name: &str) -> bool {
    let name = strip(m.name.as_deref().unwrap_or_default()).to_lowercase();
    let me = strip(self_name).to_lowercase();
    !me.is_empty() && !name.is_empty() && (name == me || name.starts_with(&format!("{me} ")))
}

/// Submitted relay lines above the input box, stamped at or after `since`
/// (`HH:MM`, a trailing `Z` ignored), less those naming `self_name`.
///
/// Why: the parser of the double-post guard, pure so it is tested alone.
/// What: `relay-marker.py`'s `find_relays`: the stamp compares as a string,
/// so `13:2x` counts from `13:20`; a marker with no name is never own.
/// Test: `relay_marker_goldens_replay`.
pub fn find_relays<'a>(lines: &[&'a str], since: &str, self_name: &str) -> Vec<&'a str> {
    let since = since.trim_end_matches('Z');
    lines[..box_start(lines)]
        .iter()
        .filter(|l| {
            relay_line_marker(l).is_some_and(|m| m.hm.as_str() >= since && !is_own(&m, self_name))
        })
        .copied()
        .collect()
}

/// `SINCE`: `^(?:[01]\d|2[0-3]):[0-5]\dZ?$` (`$` also before a final newline).
fn valid_since(since: &str) -> bool {
    let cs: Vec<char> = since.chars().collect();
    if cs.len() < 5 {
        return false;
    }
    let hour = match cs[0] {
        '0' | '1' => is_digit(cs[1]),
        '2' => ('0'..='3').contains(&cs[1]),
        _ => false,
    };
    hour && cs[2] == ':'
        && ('0'..='5').contains(&cs[3])
        && is_digit(cs[4])
        && matches!(&cs[5..], [] | ['Z'] | ['\n'] | ['Z', '\n'])
}

/// The usage line of the verb.
fn usage() -> Outcome {
    // #12289: departure: one usage line naming the port, for both scripts.
    let line = format!(
        "usage: {} posted <session> <since HH:MMZ> [self-name]\n",
        super::cli::PROG
    );
    out(String::new(), line, 2)
}

/// `relay-marker.py <since> [self-name]` over `text` (its stdin).
///
/// Why: the guard's verdict on one capture, as the script prints it.
/// What: a `since` that is missing or malformed exits 2 with no `NONE`;
/// relays print one line each (160 characters at most), exit 1; none
/// prints `NONE`, exit 0.
/// Test: `relay_marker_goldens_replay`.
pub fn relay_marker(text: &str, args: &[String]) -> Outcome {
    let Some(since) = args.first().filter(|s| valid_since(s)) else {
        return usage();
    };
    let lines = splitlines(text);
    let me = args.get(1).map_or("", String::as_str);
    let hits = find_relays(&lines, since, me);
    if hits.is_empty() {
        return out("NONE\n".to_owned(), String::new(), 0);
    }
    let shown: Vec<&str> = hits.iter().map(|h| head(h, SHOWN)).collect();
    out(format!("{}\n", shown.join("\n")), String::new(), 1)
}

/// `posted.sh <session> <since HH:MMZ> [self-name]`.
///
/// Why: the double-post guard as one verb, reading the pane through the
/// session read seam only.
/// What: an empty session or `since` is a usage error (exit 2, no capture);
/// a capture that fails or cannot run exits 2; otherwise the capture, as
/// bash's `$(...)` reads it (NUL bytes and trailing newlines dropped), goes
/// to [`relay_marker`].
/// Test: `posted_goldens_replay_and_send_nothing`.
pub fn posted(args: &[String], tmux: &dyn SessionTmux) -> Outcome {
    let arg = |i: usize| args.get(i).map_or("", String::as_str);
    let (s, since, me) = (arg(0), arg(1), arg(2));
    if s.is_empty() || since.is_empty() {
        return usage();
    }
    let t = ExactTarget::active_window(s);
    let cannot = |why: &str| {
        let line = format!("{s} ERROR cannot capture the pane: {}\n", head(why, 120));
        out(String::new(), line, 2)
    };
    let argv = [
        "capture-pane",
        "-p",
        "-J",
        "-t",
        t.as_target(),
        "-S",
        "-400",
    ];
    let raw = match tmux.read(&argv) {
        Ok((0, raw)) => raw,
        // #12289: departure: the reader carries no stderr; name the exit code.
        Ok((code, _)) => return cannot(&format!("tmux exit {code}")),
        Err(e) => return cannot(&e.to_string()),
    };
    let mut bytes: Vec<u8> = raw.into_iter().filter(|b| *b != 0).collect();
    while bytes.last() == Some(&b'\n') {
        bytes.pop();
    }
    bytes.push(b'\n');
    let Ok(text) = String::from_utf8(bytes) else {
        // #12289: departure: the script crashes (exit 1); this exits 2.
        return out(
            String::new(),
            format!("{s} ERROR the capture is not UTF-8\n"),
            2,
        );
    };
    relay_marker(&text, &[since.to_owned(), me.to_owned()])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_marker_parser_follows_the_regex() {
        let m = relay_line_marker("› Message from @9-28-26: [Ada Architect 22:2xZ] x");
        assert_eq!(
            m,
            Some(Marker {
                name: Some("Ada".into()),
                role: "Architect",
                hm: "22:2x".into()
            })
        );
        let m = relay_line_marker("❯ [Ada  supervisor 09:05Z] x").map(|m| m.name);
        assert_eq!(m, Some(Some("Ada ".into())));
        assert!(relay_line_marker("❯[Ada Architect 09:05Z]").is_none());
        assert!(box_top_rule(&"─".repeat(10)));
        assert!(!box_top_rule(&"─".repeat(9)));
        assert!(box_top_rule("────────── review ──"));
        assert!(!box_top_rule("────────── review"));
        assert!(valid_since("23:59Z\n") && !valid_since("24:00") && !valid_since("13:00ZZ"));
    }
}
