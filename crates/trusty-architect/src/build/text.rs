//! The fixed text rules of `build_pipeline.py` and `build_waits.py`, written
//! by hand (the crate carries no regex engine, see Cargo.toml #9171 A1).
//!
//! Why: every rule is one Python `re` pattern on `str`, so `\w`, `\d` and
//! `re.I` follow Python's Unicode semantics ([`crate::pystr`]).
//! What: one function per pattern; each doc names the pattern it replaces.
//! Test: `text_rules_match_python_re`.
// #12284: the W2d build port.

use crate::pystr::{digit_value, is_word, starts_with_ci};

fn chars(s: &str) -> Vec<char> {
    s.chars().collect()
}

/// True when `text[i]` begins a word boundary run: `\b` before position `i`
/// given that `text[i]` is a word character.
fn word_start(t: &[char], i: usize) -> bool {
    i == 0 || !is_word(t[i - 1])
}

/// `\b` after position `end` given that `t[end - 1]` is a word character.
fn word_end(t: &[char], end: usize) -> bool {
    end >= t.len() || !is_word(t[end])
}

/// `re.search(r"<alternatives>", t, re.I)` for literal lowercase ASCII words;
/// an entry ending in `\b` (written `"dist\\b"`) needs a word end after it.
fn any_ci(t: &[char], words: &[&str]) -> bool {
    (0..t.len()).any(|i| {
        words.iter().any(|w| {
            let (lit, bound) = match w.strip_suffix("\\b") {
                Some(l) => (l, true),
                None => (*w, false),
            };
            starts_with_ci(&t[i..], lit) && (!bound || word_end(t, i + lit.len()))
        })
    })
}

/// `RELEASE_WF`: `release|publish|binar|dist\b|installer|package`, `re.I`.
pub(crate) fn release_wf(name: &str) -> bool {
    any_ci(
        &chars(name),
        &[
            "release",
            "publish",
            "binar",
            "dist\\b",
            "installer",
            "package",
        ],
    )
}

/// `DEPLOY_WF`: `deploy|install`, `re.I`.
pub(crate) fn deploy_wf(name: &str) -> bool {
    any_ci(&chars(name), &["deploy", "install"])
}

/// `PIN`: `\bpin(?:ned)?\b`, `re.I`.
pub(crate) fn has_pin(text: &str) -> bool {
    let t = chars(text);
    (0..t.len()).any(|i| {
        word_start(&t, i)
            && starts_with_ci(&t[i..], "pin")
            && (word_end(&t, i + 3) || (starts_with_ci(&t[i + 3..], "ned") && word_end(&t, i + 6)))
    })
}

/// `CRITIC`: `critic`, `re.I`.
pub(crate) fn has_critic(text: &str) -> bool {
    any_ci(&chars(text), &["critic"])
}

/// `VERDICT.search(text).group(1)`: `\b(APPROVE[SD]?|BLOCK(?:ED)?|CHANGES)\b`.
pub(crate) fn verdict(text: &str) -> Option<String> {
    let t = chars(text);
    let at = |i: usize, w: &str| t[i..].iter().take(w.len()).copied().eq(w.chars());
    for i in 0..t.len() {
        if !word_start(&t, i) {
            continue;
        }
        let tries: &[&str] = &[
            "APPROVES", "APPROVED", "APPROVE", "BLOCKED", "BLOCK", "CHANGES",
        ];
        for w in tries {
            if t.len() >= i + w.len() && at(i, w) && word_end(&t, i + w.len()) {
                return Some((*w).to_owned());
            }
        }
    }
    None
}

/// `[int(m.group(1)) for m in NUM.finditer(text)]` with `NUM = #(\d{1,6})\b`.
pub(crate) fn pr_numbers(text: &str) -> Vec<i64> {
    let t = chars(text);
    let mut out = Vec::new();
    let mut i = 0;
    while i < t.len() {
        if t[i] != '#' {
            i += 1;
            continue;
        }
        let run = t[i + 1..]
            .iter()
            .take_while(|c| digit_value(**c).is_some())
            .count();
        // `\d{1,6}` backtracks inside a digit run, but no `\b` sits between
        // two digits, so only a whole run of 1..=6 digits can match.
        let end = i + 1 + run;
        if (1..=6).contains(&run) && word_end(&t, end) {
            let n = t[i + 1..end].iter().fold(0i64, |acc, c| {
                acc * 10 + i64::from(digit_value(*c).unwrap_or(0))
            });
            out.push(n);
            i = end;
        } else {
            i += 1;
        }
    }
    out
}

/// `<pat>\b` matched caselessly at `i`, where `pat` ends in a digit.
fn lit_ci_then_end(t: &[char], i: usize, pat: &[char]) -> bool {
    t.len() >= i + pat.len()
        && t[i..i + pat.len()].iter().zip(pat).all(|(c, p)| {
            let mut s = String::new();
            s.push(p.to_ascii_lowercase());
            starts_with_ci(std::slice::from_ref(c), &s)
        })
        && word_end(t, i + pat.len())
}

/// `build_waits.names_pr`: `<repo>#<n>\b` or `<repo>/pull/<n>\b` (`re.I`),
/// or, when `bare_ok`, `(?<![\w/])#<n>\b`.
pub(crate) fn names_pr(text: &str, repo: &str, n: i64, bare_ok: bool) -> bool {
    let t = chars(text);
    let hash: Vec<char> = format!("{repo}#{n}").chars().collect();
    let pull: Vec<char> = format!("{repo}/pull/{n}").chars().collect();
    if (0..t.len()).any(|i| lit_ci_then_end(&t, i, &hash) || lit_ci_then_end(&t, i, &pull)) {
        return true;
    }
    if !bare_ok {
        return false;
    }
    let bare: Vec<char> = format!("#{n}").chars().collect();
    (0..t.len()).any(|i| {
        (i == 0 || !(is_word(t[i - 1]) || t[i - 1] == '/')) && lit_ci_then_end(&t, i, &bare)
    })
}

/// `build_waits.classify`: `ci`, `review`, `pin` or `other` by the text's words.
pub(crate) fn classify(text: &str) -> &'static str {
    let t: Vec<char> = text.to_lowercase().chars().collect();
    let has = |w: &str| (0..t.len()).any(|i| t[i..].iter().take(w.len()).copied().eq(w.chars()));
    let ci_word = (0..t.len())
        .any(|i| word_start(&t, i) && t[i..].starts_with(&['c', 'i']) && word_end(&t, i + 2));
    if ci_word || has("check") || has("build") {
        "ci"
    } else if has("critic") || has("review") {
        "review"
    } else if (0..t.len()).any(|i| word_start(&t, i) && t[i..].starts_with(&['p', 'i', 'n'])) {
        "pin"
    } else {
        "other"
    }
}
