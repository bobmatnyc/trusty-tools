//! The secondary guard's text patterns, matched by hand (#12286).
//!
//! Why: the crate takes no `regex` dependency (#9171), so each Python pattern
//! of `secondary_users.py` and `secondary_audit.py` is a function here that
//! answers what `re.search`, `re.sub` or `re.findall` answers.
//! What: [`redact`] (`TOKEN_RES`), [`neutralise`] (`MARKER_RE`), the Bash
//! [`DENY_PATTERNS`], [`sensitive_path`] (`SENSITIVE_PATH`), the relay's
//! class and request-id finders, and the reply filter's patterns. `\w`, `\s`
//! and `\d` are Python's Unicode classes ([`crate::pystr`]).
//! Test: `redact_matches_python_token_patterns`, `deny_patterns_match_python`,
//! `reply_patterns_match_python`; the `bash-*` and `reply-*` goldens.

use crate::pystr::{is_digit, is_space, is_word, starts_with_ci};

const REDACTED: &str = "[REDACTED]";

/// `re.sub(pattern, "[REDACTED]", s)` where `find(s, i)` is the end of the
/// match starting at `i`, if any.
fn sub_all(s: &[char], find: impl Fn(&[char], usize) -> Option<usize>) -> Vec<char> {
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        if let Some(end) = find(s, i) {
            out.extend(REDACTED.chars());
            i = end;
        } else {
            out.push(s[i]);
            i += 1;
        }
    }
    out
}

/// `literal` at `s[i..]`, then at least `min` (at most `max`) chars of `class`.
fn lit_run(
    s: &[char],
    i: usize,
    literal: &str,
    class: impl Fn(char) -> bool,
    min: usize,
    max: usize,
) -> Option<usize> {
    let lit: Vec<char> = literal.chars().collect();
    if s.get(i..i + lit.len())? != lit.as_slice() {
        return None;
    }
    let start = i + lit.len();
    let n = s[start..]
        .iter()
        .take(max)
        .take_while(|c| class(**c))
        .count();
    (n >= min).then_some(start + n)
}

/// `\b` at `i`: the word-ness of the characters either side differs.
fn boundary(s: &[char], i: usize) -> bool {
    let before = i > 0 && is_word(s[i - 1]);
    let after = s.get(i).is_some_and(|c| is_word(*c));
    before != after
}

fn alnum(c: char) -> bool {
    c.is_ascii_alphanumeric()
}

/// `\b[A-Fa-f0-9]{32,}\b`: the greedy hex run must end at a non-word char.
fn hex_run(s: &[char], i: usize) -> Option<usize> {
    if !boundary(s, i) {
        return None;
    }
    let n = s[i..].iter().take_while(|c| c.is_ascii_hexdigit()).count();
    let end = i + n;
    (n >= 32 && !s.get(end).is_some_and(|c| is_word(*c))).then_some(end)
}

fn long_class(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '_' | '-')
}

/// `re.sub(r"\b[A-Za-z0-9+/_-]{40,}\b", ...)`. The class holds non-word
/// characters, so the greedy run backs off to its last `\b`; that last
/// boundary depends only on the run, so it is found once per run (a start
/// inside a long run must not rescan it).
fn sub_long(s: &[char]) -> Vec<char> {
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    // (run end, last boundary in the run) for the run holding `i`.
    let mut run: Option<(usize, Option<usize>)> = None;
    while i < s.len() {
        if long_class(s[i]) && boundary(s, i) {
            let last = match run {
                Some((end, last)) if i < end => last,
                _ => {
                    let end = i + s[i..].iter().take_while(|c| long_class(**c)).count();
                    let last = (i + 1..=end).rev().find(|&j| boundary(s, j));
                    run = Some((end, last));
                    last
                }
            };
            if let Some(j) = last.filter(|&j| j >= i + 40) {
                out.extend(REDACTED.chars());
                i = j;
                continue;
            }
        }
        out.push(s[i]);
        i += 1;
    }
    out
}

/// `redact(text)`: every `TOKEN_RES` pattern replaced by `[REDACTED]`, in order.
pub(crate) fn redact(text: &str) -> String {
    let mut s: Vec<char> = text.chars().collect();
    s = sub_all(&s, |s, i| lit_run(s, i, "ghp_", alnum, 20, usize::MAX));
    s = sub_all(&s, |s, i| {
        let kind = s.get(i + 3)?;
        if !"abprs".contains(*kind) {
            return None;
        }
        lit_run(s, i, "xox", |_| false, 0, 0)?;
        lit_run(s, i + 4, "-", |c| alnum(c) || c == '-', 10, usize::MAX)
    });
    s = sub_all(&s, |s, i| {
        lit_run(
            s,
            i,
            "AKIA",
            |c| c.is_ascii_digit() || c.is_ascii_uppercase(),
            16,
            16,
        )
    });
    s = sub_all(&s, |s, i| {
        lit_run(
            s,
            i,
            "sk-",
            |c| alnum(c) || c == '_' || c == '-',
            16,
            usize::MAX,
        )
    });
    s = sub_all(&s, |s, i| {
        let ws = lit_run(s, i, "Bearer", is_space, 1, usize::MAX)?;
        let class = |c: char| alnum(c) || "._~+/-".contains(c);
        let n = s[ws..].iter().take_while(|c| class(**c)).count();
        (n >= 16).then_some(ws + n)
    });
    s = sub_all(&s, hex_run);
    sub_long(&s).into_iter().collect()
}

/// `neutralise(text)`: each `MARKER_RE` match becomes `(escaped marker: ...)`,
/// then every ```` ``` ```` becomes `'''`.
pub(crate) fn neutralise(text: &str) -> String {
    const KEYWORDS: [&str; 4] = ["secondary user", "via codex", "supervisor", "architect"];
    let s: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < s.len() {
        if s[i] == '[' {
            let close = s[i + 1..]
                .iter()
                .position(|c| *c == ']' || *c == '\n')
                .map(|k| i + 1 + k);
            if let Some(k) = close.filter(|&k| s[k] == ']') {
                let inner = &s[i + 1..k];
                if (0..inner.len()).any(|j| KEYWORDS.iter().any(|w| starts_with_ci(&inner[j..], w)))
                {
                    out.push_str("(escaped marker: ");
                    out.extend(inner.iter());
                    out.push(')');
                    i = k + 1;
                    continue;
                }
            }
        }
        out.push(s[i]);
        i += 1;
    }
    out.replace("```", "'''")
}

/// `lit` at `s[p..]`.
fn lit(s: &[char], p: usize, lit: &str) -> bool {
    let mut k = p;
    for c in lit.chars() {
        if s.get(k) != Some(&c) {
            return false;
        }
        k += 1;
    }
    true
}

/// `\b(a|b)\s+(c)...` at `i`: each slot's alternatives in order, `\s+`
/// between slots, and a `\b` after the last slot when `tail_b`.
fn words_at(s: &[char], i: usize, slots: &[&[&str]], tail_b: bool) -> bool {
    if !boundary(s, i) {
        return false;
    }
    let mut p = i;
    for (n, alts) in slots.iter().enumerate() {
        if n > 0 {
            let ws = s[p..].iter().take_while(|c| is_space(**c)).count();
            if ws == 0 {
                return false;
            }
            p += ws;
        }
        let last = n + 1 == slots.len();
        let fits = |w: &str| {
            let len = w.chars().count();
            lit(s, p, w) && (!(last && tail_b) || boundary(s, p + len))
        };
        match alts.iter().copied().find(|w| fits(w)) {
            Some(w) => p += w.chars().count(),
            None => return false,
        }
    }
    true
}

fn search(s: &[char], at: impl Fn(&[char], usize) -> bool) -> bool {
    (0..=s.len()).any(|i| at(s, i))
}

fn contains(s: &[char], lit: &str) -> bool {
    let l: Vec<char> = lit.chars().collect();
    s.windows(l.len()).any(|w| w == l.as_slice())
}

/// `\.env\b`: `.env` followed by a non-word character or the end.
fn dot_env(s: &[char]) -> bool {
    let l: Vec<char> = ".env".chars().collect();
    (0..s.len()).any(|i| s[i..].starts_with(&l) && !s.get(i + 4).is_some_and(|c| is_word(*c)))
}

/// `(^|[<lead>])owner/`.
fn owner_slash(s: &[char], lead: impl Fn(char) -> bool) -> bool {
    (0..s.len()).any(|i| lit(s, i, "owner/") && (i == 0 || lead(s[i - 1])))
}

/// `DENY_PATTERNS`: `(pattern text, rule)`, tried in order on the lowered command.
pub(crate) const DENY_PATTERNS: [(&str, &str); 10] = [
    (r"\bgh\s+pr\s+merge", "SU-15"),
    (r"\bgit\s+(push|tag)\b", "SU-15"),
    (r"\blaunchctl\b", "SU-14"),
    (r"\b(kill|killall|pkill)\b", "SU-14"),
    (r"local/user\.md", "SU-27"),
    (r#"(^|[\s/'\"])owner/"#, "SU-27"),
    (r"\.env\b", "SU-27"),
    (r"credential|\.aws|\.ssh|secret", "SU-27"),
    (r"local/users", "SU-19"),
    (r"\.claude", "SU-19"),
];

/// `re.search(DENY_PATTERNS[n].0, low)`.
pub(crate) fn deny_pattern(n: usize, low: &[char]) -> bool {
    match n {
        0 => search(low, |s, i| {
            words_at(s, i, &[&["gh"], &["pr"], &["merge"]], false)
        }),
        1 => search(low, |s, i| {
            words_at(s, i, &[&["git"], &["push", "tag"]], true)
        }),
        2 => search(low, |s, i| words_at(s, i, &[&["launchctl"]], true)),
        3 => search(low, |s, i| {
            words_at(s, i, &[&["kill", "killall", "pkill"]], true)
        }),
        4 => contains(low, "local/user.md"),
        5 => owner_slash(low, |c| is_space(c) || matches!(c, '/' | '\'' | '"')),
        6 => dot_env(low),
        7 => ["credential", ".aws", ".ssh", "secret"]
            .iter()
            .any(|w| contains(low, w)),
        8 => contains(low, "local/users"),
        _ => contains(low, ".claude"),
    }
}

/// `SENSITIVE_PATH.search(p)` (case-sensitive).
pub(crate) fn sensitive_path(p: &str) -> bool {
    let s: Vec<char> = p.chars().collect();
    contains(&s, "local/user.md")
        || owner_slash(&s, |c| c == '/')
        || dot_env(&s)
        || contains(&s, "credential")
        || contains(&s, ".ssh")
        || contains(&s, "secret")
        || contains(&s, "local/users/")
}

/// `[a-z]` under `re.IGNORECASE`.
fn az_ci(c: char) -> bool {
    c.is_ascii_alphabetic() || matches!(c, '\u{130}' | '\u{131}' | '\u{17f}' | '\u{212a}')
}

/// `re.search(r"class:\s*([a-z]+)", text, re.I).group(1)`.
pub(crate) fn find_class(text: &str) -> Option<String> {
    let s: Vec<char> = text.chars().collect();
    (0..s.len()).find_map(|i| {
        if !starts_with_ci(&s[i..], "class:") {
            return None;
        }
        let p = i + 6 + s[i + 6..].iter().take_while(|c| is_space(**c)).count();
        let n = s[p..].iter().take_while(|c| az_ci(**c)).count();
        (n > 0).then(|| s[p..p + n].iter().collect())
    })
}

fn req_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

/// `re.search(r"\breq\s+([A-Za-z0-9_-]+)", text).group(1)`.
pub(crate) fn find_req(text: &str) -> Option<String> {
    let s: Vec<char> = text.chars().collect();
    (0..s.len()).find_map(|i| {
        if !(boundary(&s, i) && s[i..].starts_with(&['r', 'e', 'q'])) {
            return None;
        }
        let ws = s[i + 3..].iter().take_while(|c| is_space(**c)).count();
        let p = i + 3 + ws;
        let n = s[p..].iter().take_while(|c| req_char(**c)).count();
        (ws > 0 && n > 0).then(|| s[p..p + n].iter().collect())
    })
}

/// `re.search(r"(^|[\s/(])(local|owner)/", text)`.
pub(crate) fn private_path(text: &str) -> bool {
    let s: Vec<char> = text.chars().collect();
    (0..s.len()).any(|i| {
        let lead = i == 0 || is_space(s[i - 1]) || s[i - 1] == '/' || s[i - 1] == '(';
        lead && (s[i..].starts_with(&['l', 'o', 'c', 'a', 'l', '/'])
            || s[i..].starts_with(&['o', 'w', 'n', 'e', 'r', '/']))
    })
}

fn lower_alnum(c: char) -> bool {
    c.is_ascii_lowercase() || c.is_ascii_digit()
}

/// `re.findall(r"\btm-[a-z0-9]+(?:-[a-z0-9]+)*", text)`.
pub(crate) fn session_names(text: &str) -> Vec<String> {
    let s: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < s.len() {
        let head = boundary(&s, i) && s[i..].starts_with(&['t', 'm', '-']);
        let first = if head {
            s[i + 3..].iter().take_while(|c| lower_alnum(**c)).count()
        } else {
            0
        };
        if first == 0 {
            i += 1;
            continue;
        }
        let mut end = i + 3 + first;
        while s.get(end) == Some(&'-') {
            let more = s[end + 1..].iter().take_while(|c| lower_alnum(**c)).count();
            if more == 0 {
                break;
            }
            end += 1 + more;
        }
        out.push(s[i..end].iter().collect());
        i = end;
    }
    out
}

/// `re.search(r"\$\s?\d", t) or re.search(r"\b[GP](?=[0-9a-km-np-z]*\d)[0-9a-km-np-z]{2}\b", t)`.
pub(crate) fn money_or_goal(text: &str) -> bool {
    let s: Vec<char> = text.chars().collect();
    let dollar = (0..s.len()).any(|i| {
        s[i] == '$'
            && (s.get(i + 1).is_some_and(|c| is_digit(*c))
                || (s.get(i + 1).is_some_and(|c| is_space(*c))
                    && s.get(i + 2).is_some_and(|c| is_digit(*c))))
    });
    let class = |c: char| c.is_ascii_digit() || (c.is_ascii_lowercase() && c != 'l' && c != 'o');
    let goal = (0..s.len()).any(|i| {
        let pair = |k: usize| s.get(i + k).is_some_and(|c| class(*c));
        matches!(s[i], 'G' | 'P')
            && boundary(&s, i)
            && pair(1)
            && pair(2)
            && boundary(&s, i + 3)
            && (s[i + 1].is_ascii_digit() || s[i + 2].is_ascii_digit())
    });
    dollar || goal
}

#[cfg(test)]
#[path = "text_tests.rs"]
mod tests;
