//! `dashboard_mask.py`: `mask_pane_text`, the masker every pane tail passes
//! before the dashboard shows it.
//!
//! Why: a pane shows whatever the session printed, keys included; the tail
//! provider ([`super::pane_tail`]) masks with this before anything leaves.
//! What: [`mask_pane_text`] strips ANSI/OSC escapes and control bytes,
//! masks secrets split over a row break ([`mask_row_breaks`]) when asked,
//! masks every secret-shaped span in place as `[masked:<shape>]` (PEM armor
//! first, then `_RULES`, then long mixed-case base64 runs), keeps the last
//! `max_lines` lines and cuts each to `max_line_len` characters plus `…`.
//! Test: `pane_tail_matches_python_goldens` (tests/views_parity.rs).
// #12299: W4b slice 3.

use super::pane_tail_rules::RX;
use super::pyre::{Budget, Exhausted, Match, finditer, sub};

/// The input kept, from the end, before any pattern runs.
const INPUT_MAX: usize = 128 * 1024;
/// Characters of a multi-row token carried to the next row break.
const CARRY_MAX: usize = 1024;
/// The cut mark.
const TRUNC: &str = "…";
/// The shape of a text whose scan spent its step budget (#12299).
const UNSCANNED: &str = "unscanned";

/// `[masked:<shape>]`.
fn mark(shape: &str) -> String {
    format!("[masked:{shape}]")
}

/// `_WORD.fullmatch(seg)`: `(?:[A-Z]?[a-z]+)+[0-9]*|[A-Z]+[0-9]*|[0-9]+`.
fn is_word_segment(seg: &str) -> bool {
    let letters: Vec<char> = seg.chars().take_while(char::is_ascii_alphabetic).collect();
    let digits_only = seg.chars().skip(letters.len()).all(|c| c.is_ascii_digit());
    if !digits_only {
        return false;
    }
    let Some(last) = letters.last() else {
        return !seg.is_empty();
    };
    let camel = last.is_ascii_lowercase()
        && !letters
            .windows(2)
            .any(|w| w[0].is_ascii_uppercase() && w[1].is_ascii_uppercase());
    camel || letters.iter().all(char::is_ascii_uppercase)
}

/// `_b64(m) != m.group(0)`: a mixed-case run that is not a path of words.
fn b64_is_secret(s: &str) -> bool {
    s.chars().any(|c| c.is_ascii_uppercase())
        && s.chars().any(|c| c.is_ascii_lowercase())
        && !s.split('/').filter(|x| !x.is_empty()).all(is_word_segment)
}

/// `strip_escapes(text)`: CRLF and lone CR become LF, escapes and control
/// bytes go.
fn strip_escapes(text: &str, b: &Budget) -> Result<String, Exhausted> {
    let lf = text.replace("\r\n", "\n").replace('\r', "\n");
    Ok(sub(&RX.esc, &lf, b, |_, _| String::new())?
        .chars()
        .filter(|c| !matches!(*c, '\x00'..='\x08' | '\x0b'..='\x1f' | '\x7f'..='\u{9f}'))
        .collect())
}

/// `_mask_armor(text)`: every armored block masked, one whose BEGIN or END
/// lies outside the text included.
fn mask_armor(text: &str, b: &Budget) -> Result<String, Exhausted> {
    let t: Vec<char> = text.chars().collect();
    let (mut out, mut pos, mut start) = (String::new(), 0usize, None::<usize>);
    for m in finditer(&RX.armor, &t, b)? {
        if m.group(&t, 0) == "BEGIN" {
            start.get_or_insert(m.start);
            continue;
        }
        let first = start.unwrap_or(pos);
        out.extend(&t[pos..first]);
        out.push_str(&mark("pem"));
        (pos, start) = (m.end, None);
    }
    if let Some(s) = start {
        out.extend(&t[pos..s]);
        out.push_str(&mark("pem"));
        pos = t.len();
    }
    out.extend(&t[pos..]);
    Ok(out)
}

/// `mask_secrets(text)`: every secret-shaped span replaced in place.
fn mask_secrets(text: &str, b: &Budget) -> Result<String, Exhausted> {
    let mut s = mask_armor(text, b)?;
    for r in &RX.rules {
        s = sub(&r.pattern, &s, b, |m: &Match, t: &[char]| match r.keep {
            Some(suffix) => format!("{}{}{suffix}", m.group(t, 0), mark(r.shape)),
            None => mark(r.shape),
        })?;
    }
    sub(&RX.b64, &s, b, |m, t| {
        let run: String = t[m.start..m.end].iter().collect();
        if b64_is_secret(&run) {
            mark("base64")
        } else {
            run
        }
    })
}

/// A secret span: `(value start, end, shape, match start)`.
type Span = (usize, usize, &'static str, usize);

/// `_spans(text)`: every secret span.
fn spans(t: &[char], b: &Budget) -> Result<Vec<Span>, Exhausted> {
    let mut out = Vec::new();
    for r in &RX.rules {
        for m in finditer(&r.pattern, t, b)? {
            let start = if r.pattern.groups > 0 {
                m.caps[0].map_or(m.start, |g| g.1)
            } else {
                m.start
            };
            out.push((start, m.end, r.shape, m.start));
        }
    }
    for m in finditer(&RX.b64, t, b)? {
        if b64_is_secret(&t[m.start..m.end].iter().collect::<String>()) {
            out.push((m.start, m.end, "base64", m.start));
        }
    }
    Ok(out)
}

/// Why: `mask_row_breaks(lines)`: a secret an application wrapped over a
/// row break is masked on both sides of the break.
/// What: each break is tested on the two rows joined; a span from the upper
/// row into the lower one masks the upper row from its value start and the
/// lower row up to its end; a token span covering the lower row whole
/// carries to the next break (an `auth`/`secret` span does not).
/// Test: `pane_tail_matches_python_goldens` (`tail-wrapped-token-chain`).
fn mask_row_breaks(lines: &[Vec<char>], budget: &Budget) -> Result<Vec<String>, Exhausted> {
    let n = lines.len();
    let mut head: Vec<(usize, &str)> = vec![(0, ""); n];
    let mut tail: Vec<Option<(usize, &str)>> = vec![None; n];
    let mut carry: Vec<char> = Vec::new();
    for i in 0..n.saturating_sub(1) {
        let carried = !carry.is_empty();
        let below = &lines[i + 1];
        let mut joined = if carried {
            std::mem::take(&mut carry)
        } else {
            lines[i].clone()
        };
        let b = joined.len();
        joined.extend_from_slice(below);
        for (start, end, shape, mstart) in spans(&joined, budget)? {
            if !(mstart < b && b < end) {
                continue;
            }
            if !carried && start < b && tail[i].is_none_or(|(ts, _)| start < ts) {
                tail[i] = Some((start, shape));
            }
            if end - b > head[i + 1].0 {
                head[i + 1] = (end - b, shape);
            }
            if end - b >= below.len() && shape != "auth" && shape != "secret" {
                let from = &joined[start..];
                carry = from[from.len().saturating_sub(CARRY_MAX)..].to_vec();
            }
        }
    }
    Ok(lines
        .iter()
        .zip(head)
        .zip(tail)
        .map(|((row, (h, hs)), t)| {
            let (t, ts) = t.unwrap_or((row.len(), ""));
            if h == 0 && t >= row.len() {
                row.iter().collect()
            } else if t <= h {
                mark(if hs.is_empty() { ts } else { hs })
            } else {
                let mut s = if h > 0 { mark(hs) } else { String::new() };
                s.extend(&row[h..t]);
                if t < row.len() {
                    s.push_str(&mark(ts));
                }
                s
            }
        })
        .collect())
}

/// `_cut(line, n)`: `n` characters plus `…`, a cut marker fragment dropped.
fn cut(line: &str, n: usize) -> String {
    let c: Vec<char> = line.chars().collect();
    if c.len() <= n {
        return line.to_owned();
    }
    let mut head = &c[..n];
    if let Some(i) = head.iter().rposition(|x| *x == '[') {
        let rest: String = head[i + 1..].iter().collect();
        let partial = "masked".starts_with(rest.as_str())
            || rest
                .strip_prefix("masked:")
                .is_some_and(|s| s.chars().all(|x| x.is_ascii_lowercase() || x == '-'));
        if partial {
            head = &head[..i];
        }
    }
    let mut out: String = head.iter().collect();
    out.push_str(TRUNC);
    out
}

/// Why: `mask_pane_text(text, max_lines=, max_line_len=, hard_wraps=)`, the
/// one gate pane text passes before it is served.
/// What: the last [`INPUT_MAX`] characters (their first, partial line
/// dropped), escapes stripped, row breaks masked when `hard_wraps`, secrets
/// masked over the whole text, then the last `max_lines` lines, each cut to
/// `max_line_len`. `max_lines` 0 or empty text gives `""`. One step
/// [`Budget`] covers every scan of the kept text; a text that spends it is
/// masked whole as `[masked:unscanned]`: fail closed, where Python would
/// backtrack for minutes (a deliberate divergence).
/// Test: `pane_tail_matches_python_goldens`,
/// `a_jwt_prefix_run_to_input_max_finishes_and_is_masked`,
/// `a_full_plain_tail_stays_well_inside_the_budget`.
pub(crate) fn mask_pane_text(
    text: &str,
    max_lines: usize,
    max_line_len: usize,
    hard_wraps: bool,
) -> String {
    if max_lines == 0 || text.is_empty() {
        return String::new();
    }
    let mut owned;
    let mut text = text;
    let count = text.chars().count();
    if count > INPUT_MAX {
        let skip = text
            .char_indices()
            .nth(count - INPUT_MAX)
            .map_or(0, |(i, _)| i);
        owned = text[skip..].to_owned();
        owned = owned
            .split_once('\n')
            .map_or_else(String::new, |(_, r)| r.to_owned());
        text = &owned;
    }
    // See #12299: an exhausted budget masks the whole text, never returns it.
    let b = Budget::for_chars(text.chars().count());
    let masked = mask_within(text, hard_wraps, &b).unwrap_or_else(|Exhausted| mark(UNSCANNED));
    let lines: Vec<&str> = masked.split('\n').collect();
    let keep = lines.len().saturating_sub(max_lines);
    lines[keep..]
        .iter()
        .map(|l| cut(l, max_line_len))
        .collect::<Vec<_>>()
        .join("\n")
}

/// [`mask_pane_text`]'s escape strip, row-break and secret passes,
/// spending `b`.
fn mask_within(text: &str, hard_wraps: bool, b: &Budget) -> Result<String, Exhausted> {
    let mut s = strip_escapes(text, b)?;
    if hard_wraps {
        let rows: Vec<Vec<char>> = s.split('\n').map(|r| r.chars().collect()).collect();
        s = mask_row_breaks(&rows, b)?.join("\n");
    }
    mask_secrets(&s, b)
}

#[cfg(test)]
mod tests {
    use super::super::pyre::{STEPS_PER_CHAR, finishes_within};
    use super::*;

    #[test]
    fn word_segments_follow_the_python_pattern() {
        for (seg, ok) in [
            ("Users", true),
            ("ApplicationSupport", true),
            ("Data1", true),
            ("ABC9", true),
            ("123", true),
            ("aB", false),
            ("AAb", false),
            ("a+b", false),
        ] {
            assert_eq!(is_word_segment(seg), ok, "{seg}");
        }
    }

    #[test]
    fn a_cut_drops_a_partial_marker() {
        assert_eq!(cut("abc[mask", 7), "abc…");
        assert_eq!(cut("abc[x12", 6), "abc[x1…");
    }

    // See #12299: STEPS_PER_CHAR leaves an ordinary full tail 4x headroom.
    #[test]
    fn a_full_plain_tail_stays_well_inside_the_budget() {
        let row = "2026-12-03T07:08:12Z INFO compiling trusty-architect v0.1.0 \
            (/home/dev/src/crates/trusty-architect) --features=default \
            commit 3f9a2c1d8e7b6a5f4e3d2c1b0a9f8e7d6c5b4a3f api_key=<unset> \
            https://example.com/api/v1/items?page=2 [ok] 42 files, 0 errors\n";
        let text = row.repeat(INPUT_MAX / row.len());
        let n = text.chars().count();
        let b = Budget::for_chars(n);
        let start = b.left();
        assert!(mask_within(&text, true, &b).is_ok());
        let per_char = (start - b.left()).div_ceil(n);
        eprintln!("tail steps per char: {per_char}");
        assert!(per_char * 4 <= STEPS_PER_CHAR, "{per_char} steps per char");
    }

    // See #12299: the jwt rule is quadratic on `-eyJ` repeated.
    #[test]
    fn a_jwt_prefix_run_to_input_max_finishes_and_is_masked() {
        let secret = "aBaBaBaBaBaBaBaBaBaBaBaBaBaBaBaBaBaBaBaB";
        let head = format!("{secret}\n");
        let reps = (INPUT_MAX - head.chars().count()) / 4;
        let text = format!("{head}{}", "-eyJ".repeat(reps));
        assert!(text.chars().count() <= INPUT_MAX);
        let out = finishes_within(5, move || mask_pane_text(&text, 200, 300, true));
        assert!(!out.contains(secret) && !out.contains("eyJ"), "{out:.80}");
        assert_eq!(out, "[masked:unscanned]");
    }
}
