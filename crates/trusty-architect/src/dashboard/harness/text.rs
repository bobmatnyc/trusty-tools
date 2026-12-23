//! The harness's text rules: `_iso`, `one_line`, the `_SECRET` and
//! `_TOKENS` redactions, `_scrub`, `_doc_denied` and the `-NN` suffix.
//!
//! Why: the crate takes no regex dependency, so the two redaction patterns
//! of `dashboard_harness.py` are matched by hand with `re`'s semantics
//! (`IGNORECASE` with its `ı İ ſ K` fixes, Unicode `\s`, `\S` and `\b`).
//! What: [`secret_sub`] is `_SECRET.sub(group(1) + "=[redacted]")`,
//! [`tokens_sub`] is `_TOKENS.sub("[redacted]")`; the rest are one-liners.
//! Test: `harness_text_matches_python` (src/dashboard/harness/tests.rs).

use crate::pyjson_load::PyValue;
use crate::pystr::{fold_eq, is_space, is_word};

/// `TEXT_MAX`.
pub(crate) const TEXT_MAX: usize = 160;
const DOC_TEXT_MAX: usize = 20_000;
const SECRET_WORDS: [&str; 5] = ["secret", "token", "password", "passwd", "bearer"];
const TOKEN_PREFIXES: [&str; 7] = [
    "ghp_",
    "gho_",
    "github_pat_",
    "sk-",
    "xoxb-",
    "xoxp-",
    "akia",
];

/// `_iso(ts)`: the epoch of the first 19 characters of a string, UTC.
pub(crate) fn iso(v: Option<&PyValue>) -> Option<f64> {
    match v? {
        PyValue::Str(s) => iso_str(s),
        _ => None,
    }
}

/// `_iso` on a string.
pub(crate) fn iso_str(s: &str) -> Option<f64> {
    let head: String = s.chars().take(19).collect();
    crate::pystrptime::strptime(&head, "%Y-%m-%dT%H:%M:%S").map(|(us, _)| us as f64 / 1e6)
}

/// Caseless match of a lowercase ASCII word at `at`; the end index.
fn word_at(t: &[char], at: usize, word: &str) -> Option<usize> {
    let mut i = at;
    for p in word.chars() {
        if p == '_' || p == '-' {
            (t.get(i) == Some(&p)).then_some(())?;
        } else {
            fold_eq(*t.get(i)?, p).then_some(())?;
        }
        i += 1;
    }
    Some(i)
}

/// `(secret|token|password|passwd|api[_-]?key|bearer)` at `at`: group end.
fn secret_word(t: &[char], at: usize) -> Option<usize> {
    for (n, w) in SECRET_WORDS.iter().enumerate() {
        if n == 4 {
            // `api[_-]?key` sits before `bearer` in the alternation.
            if let Some(e) = word_at(t, at, "api") {
                let e2 = match t.get(e) {
                    Some('_' | '-') => word_at(t, e + 1, "key"),
                    _ => None,
                };
                if let Some(e2) = e2.or_else(|| word_at(t, e, "key")) {
                    return Some(e2);
                }
            }
        }
        if let Some(e) = word_at(t, at, w) {
            return Some(e);
        }
    }
    None
}

/// `\s*[:=]\s*\S+` from `at`: the match end.
fn secret_tail(t: &[char], at: usize) -> Option<usize> {
    let mut i = at;
    while t.get(i).is_some_and(|c| is_space(*c)) {
        i += 1;
    }
    matches!(t.get(i), Some(':' | '=')).then_some(())?;
    i += 1;
    while t.get(i).is_some_and(|c| is_space(*c)) {
        i += 1;
    }
    let start = i;
    while t.get(i).is_some_and(|c| !is_space(*c)) {
        i += 1;
    }
    (i > start).then_some(i)
}

/// `_SECRET.sub(lambda m: m.group(1) + "=[redacted]", s)`.
pub(crate) fn secret_sub(s: &str) -> String {
    let t: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < t.len() {
        let hit = secret_word(&t, i).and_then(|g| secret_tail(&t, g).map(|e| (g, e)));
        match hit {
            Some((g, e)) => {
                out.extend(&t[i..g]);
                out.push_str("=[redacted]");
                i = e;
            }
            None => {
                out.push(t[i]);
                i += 1;
            }
        }
    }
    out
}

/// `[A-Za-z0-9_\-]` under `IGNORECASE`.
fn token_char(c: char) -> bool {
    c.is_ascii_alphanumeric()
        || c == '_'
        || c == '-'
        || matches!(c, '\u{130}' | '\u{131}' | '\u{17f}' | '\u{212a}')
}

/// `_TOKENS.sub("[redacted]", s)`.
pub(crate) fn tokens_sub(s: &str) -> String {
    let t: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < t.len() {
        let boundary = i == 0 || !is_word(t[i - 1]);
        let hit = boundary
            .then(|| {
                TOKEN_PREFIXES.iter().find_map(|p| {
                    let e = word_at(&t, i, p)?;
                    let run = t[e..].iter().take_while(|c| token_char(**c)).count();
                    (run >= 12).then_some(e + run)
                })
            })
            .flatten();
        match hit {
            Some(e) => {
                out.push_str("[redacted]");
                i = e;
            }
            None => {
                out.push(t[i]);
                i += 1;
            }
        }
    }
    out
}

/// `s[:n]` in characters.
pub(crate) fn chars(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// `str(v or "")`.
pub(crate) fn str_or_empty(v: Option<&PyValue>) -> String {
    match v {
        Some(v) if crate::pyval::truthy(v) => crate::pyval::py_str(v),
        _ => String::new(),
    }
}

/// `one_line(text, n)`: whitespace collapsed, secrets redacted, cut to `n`
/// characters with `…`.
pub(crate) fn one_line(v: Option<&PyValue>, n: usize) -> String {
    let s = secret_sub(&crate::pystr::collapse_space(&str_or_empty(v)));
    if s.chars().count() <= n {
        return s;
    }
    let mut cut = chars(&s, n.saturating_sub(1));
    cut.push('…');
    cut
}

/// `one_line` on a plain string.
pub(crate) fn one_line_str(s: &str, n: usize) -> String {
    one_line(Some(&PyValue::Str(s.to_owned())), n)
}

/// `_scrub(text)`: tokens redacted over the first `DOC_TEXT_MAX`
/// characters, then secrets per `\n` line.
pub(crate) fn scrub(v: Option<&PyValue>) -> String {
    let text = tokens_sub(&chars(&str_or_empty(v), DOC_TEXT_MAX));
    text.split('\n')
        .map(secret_sub)
        .collect::<Vec<_>>()
        .join("\n")
}

/// `_doc_denied(path)`: a secret-named file, or one under `node_modules`,
/// `target` or `.git`.
pub(crate) fn doc_denied(path: &str) -> bool {
    let base = crate::lifecycle::pyos::basename(path).to_lowercase();
    let named = ["secret", "credential", ".env", "id_rsa"]
        .iter()
        .any(|w| base.contains(w))
        || [".pem", ".key", ".p12", ".pfx"]
            .iter()
            .any(|e| base.ends_with(e));
    named
        || path
            .split('/')
            .any(|p| matches!(p, "node_modules" | "target" | ".git"))
}

/// `re.sub(r"-\d+$", "", s)`: one trailing `-<digits>` removed (`$` also
/// matches before a final newline).
pub(crate) fn strip_dash_digits(s: &str) -> String {
    let (body, nl) = match s.strip_suffix('\n') {
        Some(b) => (b, "\n"),
        None => (s, ""),
    };
    for (b, tail) in [(body, nl), (s, "")] {
        if let Some(i) = b.rfind('-') {
            let d = &b[i + 1..];
            if !d.is_empty() && d.chars().all(crate::pystr::is_digit) {
                return format!("{}{tail}", &b[..i]);
            }
        }
    }
    s.to_owned()
}

/// `round(x, 1)`.
pub(crate) fn round1(x: f64) -> f64 {
    format!("{x:.1}").parse().unwrap_or(x)
}
