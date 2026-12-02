//! The text matchers of `dashboard_build.py`: `ISSUE_REF`, `BRANCH_NUM`,
//! the `key=value` job-log fields and the gate-report searches.
//!
//! Why: the crate has no regex engine (#9171 A1); each pattern is a hand
//! matcher that reproduces the regex's backtracking for its inputs.
//! What: [`issue_refs`], [`branch_num`], [`kv_fields`], [`search_class`]
//! (`<head>([\w.-]+)` and `#(\d+)`), [`gate_span`] (`<runner> gate[^.;]{0,60}`)
//! and [`event_line`] (`EVENT_TS`).
//! Departure: `re.I` folds ASCII letters only (Python also folds `ſ` and `K`).
//! Test: `dashboard_build_matches_python`.
// #12293: W3d2, the dashboard_build port.

use crate::pystr::{is_digit, is_space, is_word};

fn chars(s: &str) -> Vec<char> {
    s.chars().collect()
}

/// `t[i..]` starts with `word`, ASCII case folded.
fn ci_at(t: &[char], i: usize, word: &str) -> bool {
    let w = chars(word);
    t.len() >= i + w.len()
        && w.iter()
            .zip(&t[i..])
            .all(|(a, b)| b.is_ascii() && b.to_ascii_lowercase() == *a)
}

/// `[\w.-]` (the repo-name class).
fn name_char(c: char) -> bool {
    is_word(c) || c == '.' || c == '-'
}

/// The rest of `ISSUE_REF` after the keyword: `[:\s]+(?:[\w.-]+/[\w.-]+)?#(\d+)`.
fn issue_tail(t: &[char], mut i: usize) -> Option<(String, usize)> {
    let sep = t[i..]
        .iter()
        .take_while(|c| **c == ':' || is_space(**c))
        .count();
    if sep == 0 {
        return None;
    }
    i += sep;
    let digits_at = |k: usize| -> Option<(String, usize)> {
        if t.get(k) != Some(&'#') {
            return None;
        }
        let n = t[k + 1..].iter().take_while(|c| is_digit(**c)).count();
        (n > 0).then(|| (t[k + 1..k + 1 + n].iter().collect(), k + 1 + n))
    };
    let a = t[i..].iter().take_while(|c| name_char(**c)).count();
    if a > 0 && t.get(i + a) == Some(&'/') {
        let b = t[i + a + 1..].iter().take_while(|c| name_char(**c)).count();
        if b > 0
            && let Some(hit) = digits_at(i + a + 1 + b)
        {
            return Some(hit);
        }
    }
    digits_at(i)
}

/// `[m.group(1) for m in ISSUE_REF.finditer(text)]`.
pub(crate) fn issue_refs(text: &str) -> Vec<String> {
    const WORDS: [&str; 12] = [
        "closes", "closed", "close", "fixes", "fixed", "fix", "resolves", "resolved", "resolve",
        "refs", "ref", "part of",
    ];
    let t = chars(text);
    let (mut i, mut out) = (0, Vec::new());
    while i < t.len() {
        let boundary = is_word(t[i]) && (i == 0 || !is_word(t[i - 1]));
        let hit = boundary
            .then(|| {
                WORDS
                    .iter()
                    .filter(|w| ci_at(&t, i, w))
                    .find_map(|w| issue_tail(&t, i + w.chars().count()))
            })
            .flatten();
        match hit {
            Some((n, end)) => {
                out.push(n);
                i = end;
            }
            None => i += 1,
        }
    }
    out
}

/// `BRANCH_NUM.search(branch).group(1)`:
/// `(?:^|[/_-])(?:issue-?|i-?|gh-?)?(\d{2,5})(?=[/_-]|$)`.
pub(crate) fn branch_num(branch: &str) -> Option<String> {
    let t = chars(branch);
    let ahead = |e: usize| e == t.len() || matches!(t[e], '/' | '_' | '-');
    let prefixes = ["issue-", "issue", "i-", "i", "gh-", "gh", ""];
    for p in 0..=t.len() {
        let mut starts = Vec::new();
        if p == 0 {
            starts.push(0);
        }
        if t.get(p).is_some_and(|c| matches!(c, '/' | '_' | '-')) {
            starts.push(p + 1);
        }
        for s in starts {
            for pre in prefixes {
                let pc = chars(pre);
                if !t[s..].starts_with(&pc) {
                    continue;
                }
                let d = s + pc.len();
                let run = t[d..].iter().take(5).take_while(|c| is_digit(**c)).count();
                if let Some(n) = (2..=run).rev().find(|n| ahead(d + n)) {
                    return Some(t[d..d + n].iter().collect());
                }
            }
        }
    }
    None
}

/// `dict(re.findall(r"(\w+)=(\S*)", text))`, in first-seen key order.
pub(crate) fn kv_fields(text: &str) -> Vec<(String, String)> {
    let t = chars(text);
    let (mut i, mut out) = (0, Vec::<(String, String)>::new());
    while i < t.len() {
        if !is_word(t[i]) {
            i += 1;
            continue;
        }
        let j = i + t[i..].iter().take_while(|c| is_word(**c)).count();
        if t.get(j) != Some(&'=') {
            i = j;
            continue;
        }
        let e = j + 1 + t[j + 1..].iter().take_while(|c| !is_space(**c)).count();
        let (k, v): (String, String) = (t[i..j].iter().collect(), t[j + 1..e].iter().collect());
        match out.iter_mut().find(|(x, _)| *x == k) {
            Some(slot) => slot.1 = v,
            None => out.push((k, v)),
        }
        i = e;
    }
    out
}

/// `re.search(head + r"(<class>+)", text).group(1)`.
pub(crate) fn search_class(text: &str, head: &str, class: fn(char) -> bool) -> Option<String> {
    let t = chars(text);
    let h = chars(head);
    (0..t.len()).find_map(|i| {
        if !t[i..].starts_with(&h) {
            return None;
        }
        let n = t[i + h.len()..].iter().take_while(|c| class(**c)).count();
        (n > 0).then(|| t[i + h.len()..i + h.len() + n].iter().collect())
    })
}

/// `[\w.-]`, for `sender=([\w.-]+)`.
pub(crate) fn sender_char(c: char) -> bool {
    name_char(c)
}

/// `\d`, for `#(\d+)`.
pub(crate) fn digit_char(c: char) -> bool {
    is_digit(c)
}

/// `re.search(runner + r" gate[^.;]{0,60}", text).group(0)`.
pub(crate) fn gate_span(text: &str, runner: &str) -> Option<String> {
    let t = chars(text);
    let h = chars(&format!("{runner} gate"));
    (0..t.len()).find_map(|i| {
        if h.is_empty() || !t[i..].starts_with(&h) {
            return None;
        }
        let e = i + h.len();
        let n = t[e..]
            .iter()
            .take(60)
            .take_while(|c| **c != '.' && **c != ';')
            .count();
        Some(t[i..e + n].iter().collect())
    })
}

/// `EVENT_TS.match(line)`: `^-\s*(\d{4}-\d\d-\d\dT\d\d:\d\dZ)\s+(.*)$` as
/// `(stamp, text)`.
pub(crate) fn event_line(line: &str) -> Option<(String, String)> {
    let t = chars(line);
    if t.first() != Some(&'-') {
        return None;
    }
    let s = 1 + t[1..].iter().take_while(|c| is_space(**c)).count();
    let shape = "dddd-dd-ddTdd:ddZ";
    if t.len() < s + shape.len() {
        return None;
    }
    let ok = shape
        .chars()
        .zip(&t[s..])
        .all(|(p, c)| if p == 'd' { is_digit(*c) } else { *c == p });
    let e = s + shape.len();
    let ws = t[e..].iter().take_while(|c| is_space(**c)).count();
    let rest = &t[e + ws..];
    // `.` stops at a newline, and `$` allows one trailing newline only.
    let body = rest.strip_suffix(&['\n']).unwrap_or(rest);
    (ok && ws > 0 && !body.contains(&'\n'))
        .then(|| (t[s..e].iter().collect(), body.iter().collect()))
}
