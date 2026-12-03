//! `dream_catchup.CRED`: does a prompt look like it carries a credential (#12285).
//!
//! Why: the dream digest copies the owner's prompts into a file an agent
//! reads; a prompt holding a token must be dropped whole, never quoted. The
//! crate has no regex engine, so the pattern is matched by hand.
//! What: [`looks_like_credential`] is `CRED.search(text) is not None` for the
//! eleven alternatives: `sk-`, `gh[pousr]_`, `github_pat_`, `xox[abprs]-`,
//! `AKIA` keys, JWT-shaped `eyJ..`, `Bearer` tokens, PEM private-key heads,
//! `password|passwd|secret|token|api[_-]?key` followed by `[:=]` and six
//! non-space characters (caseless), 40+ hex digits between word boundaries,
//! and 48+ base64-ish characters after a word boundary. `\s`, `\S`, `\w` and
//! `\b` use Python's Unicode classes ([`crate::pystr`]).
//! Test: `cred_matches_python_on_the_corpus` (tests/briefs_parity.rs).

use crate::pystr::{is_space, is_word, starts_with_ci};

fn run_len(c: &[char], from: usize, ok: impl Fn(char) -> bool) -> usize {
    c[from.min(c.len())..]
        .iter()
        .take_while(|x| ok(**x))
        .count()
}

fn alnum_ascii(x: char) -> bool {
    x.is_ascii_alphanumeric()
}

/// `prefix` then at least `n` chars of `class`, at `i`.
fn prefixed(c: &[char], i: usize, prefix: &str, n: usize, class: impl Fn(char) -> bool) -> bool {
    let p: Vec<char> = prefix.chars().collect();
    c[i..].starts_with(&p) && run_len(c, i + p.len(), class) >= n
}

fn boundary(c: &[char], i: usize) -> bool {
    let before = i > 0 && is_word(c[i - 1]);
    let after = i < c.len() && is_word(c[i]);
    before != after
}

fn at(c: &[char], i: usize) -> bool {
    let tail = |x: char| alnum_ascii(x) || x == '_' || x == '-';
    if prefixed(c, i, "sk-", 16, tail) || prefixed(c, i, "github_pat_", 20, is_word) {
        return true;
    }
    if c[i..].starts_with(&['g', 'h'])
        && c.get(i + 2).is_some_and(|x| "pousr".contains(*x))
        && c.get(i + 3) == Some(&'_')
        && run_len(c, i + 4, alnum_ascii) >= 20
    {
        return true;
    }
    if c[i..].starts_with(&['x', 'o', 'x'])
        && c.get(i + 3).is_some_and(|x| "abprs".contains(*x))
        && c.get(i + 4) == Some(&'-')
        && run_len(c, i + 5, |x| alnum_ascii(x) || x == '-') >= 10
    {
        return true;
    }
    if prefixed(c, i, "AKIA", 16, |x| {
        x.is_ascii_digit() || x.is_ascii_uppercase()
    }) {
        return true;
    }
    if prefixed(c, i, "eyJ", 10, tail) {
        // `[A-Za-z0-9_-]{10,}` backs off to any dot inside the run's reach: the run stops at the first non-member.
        let j = i + 3 + run_len(c, i + 3, tail);
        if c.get(j) == Some(&'.') && run_len(c, j + 1, tail) >= 10 {
            return true;
        }
    }
    if c[i..].starts_with(&['B', 'e', 'a', 'r', 'e', 'r']) {
        let ws = run_len(c, i + 6, is_space);
        if ws > 0 && run_len(c, i + 6 + ws, |x| alnum_ascii(x) || "._~+/=-".contains(x)) >= 16 {
            return true;
        }
    }
    let pem: Vec<char> = "-----BEGIN ".chars().collect();
    if c[i..].starts_with(&pem) {
        let s = i + pem.len();
        let run: String = c[s..s + run_len(c, s, |x| x.is_ascii_uppercase() || x == ' ')]
            .iter()
            .collect();
        if run.contains("PRIVATE KEY") {
            return true;
        }
    }
    if keyword_value(c, i) {
        return true;
    }
    let hex = run_len(c, i, |x| x.is_ascii_hexdigit());
    if hex >= 40 && boundary(c, i) && boundary(c, i + hex) {
        return true;
    }
    boundary(c, i) && run_len(c, i, |x| alnum_ascii(x) || "+/_-".contains(x)) >= 48
}

/// `(?i:password|passwd|secret|token|api[_-]?key)\s*[:=]\s*\S{6,}` at `i`.
fn keyword_value(c: &[char], i: usize) -> bool {
    let words = [
        "password", "passwd", "secret", "token", "apikey", "api_key", "api-key",
    ];
    words.iter().any(|w| {
        if !starts_with_ci(&c[i..], w) {
            return false;
        }
        let mut j = i + w.chars().count();
        j += run_len(c, j, is_space);
        if !matches!(c.get(j), Some(':' | '=')) {
            return false;
        }
        j += 1;
        j += run_len(c, j, is_space);
        run_len(c, j, |x| !is_space(x)) >= 6
    })
}

/// Why: a credential-like prompt is dropped from the digest, never shown.
/// What: true when any alternative of the script's `CRED` matches anywhere.
/// Test: `cred_matches_python_on_the_corpus`.
pub fn looks_like_credential(text: &str) -> bool {
    let c: Vec<char> = text.chars().collect();
    (0..c.len()).any(|i| at(&c, i))
}
