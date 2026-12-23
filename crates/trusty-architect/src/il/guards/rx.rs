//! The `datg_guards.py` regular expressions, matched by hand (#12298).
//!
//! Why: the crate takes no `regex` dependency (see `crate::pystr`), and the
//! guards' patterns use lookbehind, lookahead and `re.IGNORECASE`, which a
//! port must answer exactly as Python's `re` does.
//! What: a small backtracking matcher ([`P`]) over Python's `\w`, `\d` and
//! `\s` classes, the boolean searches built on it ([`evidence`],
//! [`state_evidence`], [`repair`]), and hand scanners for the patterns whose
//! groups are read: [`tagged_id`] (`CARD` and the `Goal:` search),
//! [`pairs`] (`PAIR`) and [`imports`] (`IMPORT`).
//! Test: `guards_golden_replays_against_the_port`.

use std::sync::LazyLock;

use crate::pystr::{fold_eq, is_digit, is_space, is_word};

/// One pattern node; every literal compares caselessly (`re.I`).
pub(super) enum P {
    /// A caseless literal (lowercase ASCII).
    Lit(&'static str),
    /// One character of a class.
    Class(fn(char) -> bool),
    /// `class{min,max}`, greedy.
    Rep(fn(char) -> bool, usize, usize),
    /// `(?:...)?`, greedy.
    Opt(Box<P>),
    /// A sequence.
    Seq(Vec<P>),
    /// Alternatives, tried in order.
    Alt(Vec<P>),
    /// `\b`.
    Bound,
    /// `(?<![...])`: the previous character is not in the class.
    NotAfter(fn(char) -> bool),
    /// `(?=...)`.
    Ahead(Box<P>),
    /// `^` without MULTILINE: the start of the text.
    Start,
}

const MAX: usize = usize::MAX;

/// Python `\b` at `i`.
fn bound(t: &[char], i: usize) -> bool {
    let before = i > 0 && is_word(t[i - 1]);
    let after = i < t.len() && is_word(t[i]);
    before != after
}

/// Matches `p` at `i` and calls `k` with each end, greedy first; true once `k` accepts.
fn m(p: &P, t: &[char], i: usize, k: &mut dyn FnMut(usize) -> bool) -> bool {
    match p {
        P::Lit(s) => {
            let n = s.chars().count();
            i + n <= t.len()
                && t[i..].iter().zip(s.chars()).all(|(&c, p)| fold_eq(c, p))
                && k(i + n)
        }
        P::Class(f) => i < t.len() && f(t[i]) && k(i + 1),
        P::Rep(f, min, max) => {
            let run = t[i..].iter().take(*max).take_while(|c| f(**c)).count();
            (*min..=run).rev().any(|n| k(i + n))
        }
        P::Opt(q) => m(q, t, i, &mut *k) || k(i),
        P::Seq(ps) => seq(ps, t, i, k),
        P::Alt(ps) => ps.iter().any(|q| m(q, t, i, &mut *k)),
        P::Bound => bound(t, i) && k(i),
        P::NotAfter(f) => !(i > 0 && f(t[i - 1])) && k(i),
        P::Ahead(q) => m(q, t, i, &mut |_| true) && k(i),
        P::Start => i == 0 && k(i),
    }
}

fn seq(ps: &[P], t: &[char], i: usize, k: &mut dyn FnMut(usize) -> bool) -> bool {
    match ps.split_first() {
        None => k(i),
        Some((first, rest)) => m(first, t, i, &mut |j| seq(rest, t, j, &mut *k)),
    }
}

/// `re.search(p, text) is not None`.
pub(super) fn search(p: &P, text: &str) -> bool {
    let t: Vec<char> = text.chars().collect();
    (0..=t.len()).any(|i| m(p, &t, i, &mut |_| true))
}

fn lit(s: &'static str) -> P {
    P::Lit(s)
}
fn lits(ss: &[&'static str]) -> P {
    P::Alt(ss.iter().copied().map(P::Lit).collect())
}
fn opt(p: P) -> P {
    P::Opt(Box::new(p))
}
fn ahead(p: P) -> P {
    P::Ahead(Box::new(p))
}
fn sp() -> P {
    P::Rep(is_space, 0, MAX)
}
/// `[a-z]` under `re.I`, `re`'s own case fixes included.
fn az(c: char) -> bool {
    c.is_ascii_alphabetic() || matches!(c, '\u{130}' | '\u{131}' | '\u{17f}' | '\u{212a}')
}
fn hex(c: char) -> bool {
    c.is_ascii_hexdigit()
}
fn af(c: char) -> bool {
    matches!(c.to_ascii_lowercase(), 'a'..='f')
}
fn not_space(c: char) -> bool {
    !is_space(c)
}
fn wdd(c: char) -> bool {
    is_word(c) || c == '.' || c == '-'
}
fn wdsd(c: char) -> bool {
    wdd(c) || c == '/'
}
fn url() -> P {
    P::Seq(vec![
        lit("http"),
        opt(lit("s")),
        lit("://"),
        P::Rep(not_space, 1, MAX),
    ])
}

/// `EVIDENCE`: a URL, `#123`, a SHA, a file path, or a run/job/message id.
static EVIDENCE: LazyLock<P> = LazyLock::new(|| {
    P::Alt(vec![
        url(),
        P::Seq(vec![
            P::NotAfter(|c| is_word(c) || c == '#'),
            lit("#"),
            P::Rep(is_digit, 1, 7),
            P::Bound,
        ]),
        P::Seq(vec![
            P::Bound,
            ahead(P::Seq(vec![P::Rep(hex, 0, MAX), P::Class(is_digit)])),
            ahead(P::Seq(vec![P::Rep(hex, 0, MAX), P::Class(af)])),
            P::Rep(hex, 7, 40),
            P::Bound,
        ]),
        P::Seq(vec![
            P::NotAfter(wdsd),
            ahead(P::Seq(vec![P::Rep(wdd, 0, MAX), P::Class(az)])),
            P::Rep(wdd, 2, MAX),
            lit("/"),
            P::Rep(wdsd, 0, MAX),
            lit("."),
            P::Rep(is_word, 1, 8),
            P::Bound,
        ]),
        P::Seq(vec![
            P::Bound,
            lits(&["run", "job", "msg", "message", "id"]),
            sp(),
            P::Alt(vec![
                P::Seq(vec![lit("#"), sp(), P::Rep(is_digit, 1, MAX)]),
                P::Seq(vec![
                    opt(P::Class(|c| c == ':' || c == '=')),
                    sp(),
                    P::Rep(is_digit, 5, MAX),
                ]),
            ]),
            P::Bound,
        ]),
    ])
});

/// `REF`: `\s*[:=#]\s*` then a URL, a token ending in a digit, or a path.
fn reference() -> P {
    P::Seq(vec![
        sp(),
        P::Class(|c| matches!(c, ':' | '=' | '#')),
        sp(),
        P::Alt(vec![
            url(),
            P::Seq(vec![P::Rep(wdsd, 0, MAX), P::Class(is_digit)]),
            P::Seq(vec![P::Rep(wdd, 1, MAX), lit("/"), P::Rep(wdsd, 1, MAX)]),
        ]),
    ])
}

/// `STATE_EVIDENCE`, highest state first.
static STATE_EVIDENCE: LazyLock<[(&str, P); 3]> = LazyLock::new(|| {
    let space_or_dash = |c: char| c == ' ' || c == '-';
    [
        (
            "acknowledged",
            P::Seq(vec![
                P::Bound,
                lits(&["reply", "ack"]),
                opt(P::Seq(vec![sp(), lits(&["id", "ref"])])),
                reference(),
            ]),
        ),
        (
            "delivered",
            P::Seq(vec![
                P::Bound,
                P::Alt(vec![
                    P::Seq(vec![
                        lit("pane"),
                        opt(P::Class(space_or_dash)),
                        lit("capture"),
                    ]),
                    lit("capture"),
                    P::Seq(vec![
                        lit("inbox"),
                        opt(P::Class(space_or_dash)),
                        lit("read"),
                    ]),
                    lit("mailbox"),
                ]),
                reference(),
            ]),
        ),
        (
            "sent",
            P::Alt(vec![
                P::Seq(vec![
                    P::Bound,
                    lits(&["msg", "message", "api", "send"]),
                    sp(),
                    opt(lit("id")),
                    sp(),
                    P::Alt(vec![
                        P::Seq(vec![lit("#"), sp(), P::Rep(is_digit, 1, MAX)]),
                        P::Seq(vec![
                            opt(P::Class(|c| c == ':' || c == '=')),
                            sp(),
                            P::Rep(is_digit, 5, MAX),
                        ]),
                        P::Seq(vec![
                            P::Class(|c| c == ':' || c == '='),
                            sp(),
                            P::Rep(|c| is_word(c) || c == '-', 6, MAX),
                        ]),
                    ]),
                ]),
                P::Seq(vec![
                    P::Bound,
                    lit("exit"),
                    sp(),
                    opt(P::Seq(vec![lit("code"), sp()])),
                    lit("0"),
                    P::Bound,
                ]),
            ]),
        ),
    ]
});

/// `REPAIR`: checker or repair work by its title or note.
static REPAIR: LazyLock<P> = LazyLock::new(|| {
    P::Alt(vec![
        P::Seq(vec![
            P::Start,
            sp(),
            P::Alt(vec![
                lits(&["repair", "check", "checker"]),
                P::Seq(vec![lit("fix"), opt(lit("-")), lit("up")]),
            ]),
            sp(),
            lit(":"),
        ]),
        P::Seq(vec![
            P::Bound,
            P::Alt(vec![
                P::Seq(vec![lit("repair"), P::Rep(is_word, 0, MAX)]),
                P::Seq(vec![lit("checker"), opt(lit("s"))]),
                P::Seq(vec![lit("flak"), lits(&["e", "es", "y", "iness"])]),
                P::Seq(vec![lit("re"), opt(lit("-")), lit("run"), opt(lit("s"))]),
                P::Seq(vec![lit("retr"), lits(&["y", "ies"])]),
                lits(&["tooling", "lint", "clippy"]),
                P::Seq(vec![
                    lit("fix "),
                    opt(lit("the ")),
                    lits(&["gate", "hook", "checker", "harness", "ci", "build"]),
                ]),
            ]),
            P::Bound,
        ]),
    ])
});

/// `EVIDENCE.search(text)`.
pub(super) fn evidence(text: &str) -> bool {
    search(&EVIDENCE, text)
}

/// The first `STATE_EVIDENCE` state whose pattern `text` matches.
pub(super) fn state_evidence(text: &str) -> Option<&'static str> {
    STATE_EVIDENCE
        .iter()
        .find(|(_, p)| search(p, text))
        .map(|(s, _)| *s)
}

/// `REPAIR.search(text)`.
pub(super) fn repair(text: &str) -> bool {
    search(&REPAIR, text)
}

/// `re.search(rf"{tag}\s*({re.escape(code)}-{kind}[0-9a-f]{{2}})\b", text)`, group 1 (case-sensitive).
// #12298: hex-only ids match the frozen copy; base-34 follows the Architect level-up
pub(super) fn tagged_id(text: &str, tag: &str, code: &str, kind: char) -> Option<String> {
    let t: Vec<char> = text.chars().collect();
    let tag: Vec<char> = tag.chars().collect();
    let id: Vec<char> = code.chars().chain(['-', kind]).collect();
    let digit = |c: char| c.is_ascii_digit() || ('a'..='f').contains(&c);
    for i in 0..t.len() {
        if !t[i..].starts_with(&tag) {
            continue;
        }
        let j = i + tag.len();
        let run = t[j..].iter().take_while(|c| is_space(**c)).count();
        for s in (0..=run).rev() {
            let k = j + s;
            let end = k + id.len() + 2;
            if end <= t.len()
                && t[k..k + id.len()] == id[..]
                && t[k + id.len()..end].iter().all(|c| digit(*c))
                && (end == t.len() || !is_word(t[end]))
            {
                return Some(t[k..end].iter().collect());
            }
        }
    }
    None
}

/// `NUM_WORDS`, in `PAIR`'s alternation order.
pub(super) const NUM_WORDS: [&str; 13] = [
    "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten",
    "eleven", "twelve",
];

/// Each `PAIR.finditer(text)` match as `(group 1, group 2)`.
pub(super) fn pairs(text: &str) -> Vec<(String, String)> {
    let t: Vec<char> = text.chars().collect();
    let before = |c: char| is_word(c) || matches!(c, ':' | '.' | '/' | '-');
    let after = |c: char| before(c) || c == '%';
    let mut out = Vec::new();
    let mut i = 0;
    while i < t.len() {
        if i > 0 && before(t[i - 1]) {
            i += 1;
            continue;
        }
        let digits = t[i..].iter().take_while(|c| is_digit(**c)).count();
        let num = if (1..=3).contains(&digits) {
            Some(digits)
        } else if digits == 0 {
            NUM_WORDS
                .iter()
                .find(|w| {
                    let w: Vec<char> = w.chars().collect();
                    i + w.len() <= t.len() && t[i..].iter().zip(&w).all(|(&c, &p)| fold_eq(c, p))
                })
                .map(|w| w.len())
        } else {
            None
        };
        let Some(n) = num.filter(|n| i + n >= t.len() || !after(t[i + n])) else {
            i += 1;
            continue;
        };
        let ws = t[i + n..].iter().take_while(|c| is_space(**c)).count();
        let w0 = i + n + ws;
        let word = if ws > 0 && w0 < t.len() && az(t[w0]) {
            1 + t[w0 + 1..]
                .iter()
                .take_while(|c| az(**c) || **c == '-')
                .count()
        } else {
            0
        };
        if word < 3 {
            i += 1;
            continue;
        }
        out.push((
            t[i..i + n].iter().collect(),
            t[w0..w0 + word].iter().collect(),
        ));
        i = w0 + word;
    }
    out
}

/// Each `IMPORT.finditer(line)` group 1: `@path` at the line start or after whitespace.
pub(super) fn imports(line: &str) -> Vec<String> {
    let t: Vec<char> = line.chars().collect();
    let first = |c: char| wdd(c);
    let run = |from: usize| from + t[from..].iter().take_while(|c| wdsd(**c)).count();
    let mut out = Vec::new();
    let mut i = 0;
    while i < t.len() {
        if t[i] != '@' || (i > 0 && !is_space(t[i - 1])) {
            i += 1;
            continue;
        }
        let r = i + 1;
        let at = |n: usize| t.get(r + n).copied();
        let end = if at(0) == Some('~') && at(1) == Some('/') && at(2).is_some_and(first) {
            Some(run(r + 2))
        } else if at(0) == Some('/') && at(1).is_some_and(first) {
            Some(run(r + 1))
        } else if at(0).is_some_and(first) {
            Some(run(r))
        } else {
            None
        };
        match end {
            Some(e) => {
                out.push(t[r..e].iter().collect());
                i = e;
            }
            None => i += 1,
        }
    }
    out
}
