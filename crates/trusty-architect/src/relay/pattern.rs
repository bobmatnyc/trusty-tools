//! The `relay_provenance.py` regular expressions, matched by hand over code points (#12298).
//!
//! Why: the crate takes no `regex` dependency (#9171 A1), and the script's
//! patterns use look-around, Unicode `\w`/`\d`/`\s` and `re.IGNORECASE`.
//! What: one function per pattern; each takes the text as `&[char]` and a
//! code-point position, as Python's `pattern.match(text, pos)` does, and
//! returns the match end (and groups) the backtracking engine would find.
//! Test: `relay_provenance_golden_replays_against_the_port`.

use crate::pystr::{fold_eq, is_digit, is_space, is_word};

/// True when `lit` occurs in `t` at `i`, exactly.
pub(crate) fn lit_at(t: &[char], i: usize, lit: &str) -> bool {
    let mut k = i;
    for c in lit.chars() {
        if t.get(k) != Some(&c) {
            return false;
        }
        k += 1;
    }
    true
}

/// The end of `lit` at `i`, when it is there.
fn lit_end(t: &[char], i: usize, lit: &str) -> Option<usize> {
    lit_at(t, i, lit).then(|| i + lit.chars().count())
}

/// `\s*` from `i`: the first index that is not Python whitespace.
pub(crate) fn skip_space(t: &[char], i: usize) -> usize {
    let mut k = i;
    while k < t.len() && is_space(t[k]) {
        k += 1;
    }
    k
}

/// `[^()\n]{1,max}` followed by `)`: (group end) when the run before the first
/// `(`, `)` or newline is 1..=max long and that character is `)`.
fn paren_run(t: &[char], i: usize, max: usize) -> Option<usize> {
    let mut k = i;
    while k < t.len() && !matches!(t[k], '(' | ')' | '\n') {
        k += 1;
    }
    let len = k - i;
    ((1..=max).contains(&len) && t.get(k) == Some(&')')).then_some(k)
}

/// One `LABEL` match: `User (ruling|instruction) \(([^()\n]{1,60})\):`.
#[derive(Debug, Clone)]
pub(crate) struct Label {
    /// Match start.
    pub(crate) start: usize,
    /// Match end.
    pub(crate) end: usize,
    /// Group 1: `ruling` or `instruction`.
    pub(crate) kind: String,
    /// Group 2: the parentheses' text.
    pub(crate) slot: String,
}

fn label_at(t: &[char], i: usize) -> Option<Label> {
    for kind in ["ruling", "instruction"] {
        let head = format!("User {kind} (");
        let Some(g) = lit_end(t, i, &head) else {
            continue;
        };
        let close = paren_run(t, g, 60)?;
        let end = lit_end(t, close, "):")?;
        return Some(Label {
            start: i,
            end,
            kind: kind.to_owned(),
            slot: t[g..close].iter().collect(),
        });
    }
    None
}

/// `LABEL.finditer(text)`.
pub(crate) fn labels(t: &[char]) -> Vec<Label> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < t.len() {
        match label_at(t, i) {
            Some(m) => {
                i = m.end;
                out.push(m);
            }
            None => i += 1,
        }
    }
    out
}

/// True when position `i` sits on a `\b` (word/non-word change) of `t`.
fn boundary(t: &[char], i: usize) -> bool {
    let before = i > 0 && is_word(t[i - 1]);
    let after = i < t.len() && is_word(t[i]);
    before != after
}

/// Caseless ASCII literal at `i`: its end.
fn ci_end(t: &[char], i: usize, lit: &str) -> Option<usize> {
    let mut k = i;
    for p in lit.chars() {
        if !t.get(k).is_some_and(|c| fold_eq(*c, p)) {
            return None;
        }
        k += 1;
    }
    Some(k)
}

/// One `CLAIM` match at `i`:
/// `\b(?:user|owner)\s+(?:ruling|instruction|decision)s?\b`, `re.I`.
fn claim_at(t: &[char], i: usize) -> Option<usize> {
    if !boundary(t, i) {
        return None;
    }
    let who = ci_end(t, i, "user").or_else(|| ci_end(t, i, "owner"))?;
    let sp = skip_space(t, who);
    if sp == who {
        return None;
    }
    for noun in ["ruling", "instruction", "decision"] {
        let Some(e) = ci_end(t, sp, noun) else {
            continue;
        };
        if let Some(s) = ci_end(t, e, "s")
            && boundary(t, s)
        {
            return Some(s);
        }
        if boundary(t, e) {
            return Some(e);
        }
    }
    None
}

/// `CLAIM.finditer(text)` as (start, end) pairs.
pub(crate) fn claims(t: &[char]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < t.len() {
        match claim_at(t, i) {
            Some(e) => {
                out.push((i, e));
                i = e.max(i + 1);
            }
            None => i += 1,
        }
    }
    out
}

/// `MARKER.match(text)`: `^\[[^\]\n]*Architect [0-9]{2}:[0-9][0-9x]Z\]`; its end.
pub(crate) fn marker(t: &[char]) -> Option<usize> {
    if t.first() != Some(&'[') {
        return None;
    }
    let mut e = 1;
    while e < t.len() && t[e] != ']' && t[e] != '\n' {
        e += 1;
    }
    if t.get(e) != Some(&']') || e < 17 {
        return None;
    }
    let s = e - 16;
    let d = |k: usize| t[k].is_ascii_digit();
    let ok = lit_at(t, s, "Architect ")
        && d(s + 10)
        && d(s + 11)
        && t[s + 12] == ':'
        && d(s + 13)
        && (d(s + 14) || t[s + 14] == 'x')
        && t[s + 15] == 'Z';
    ok.then_some(e + 1)
}

const ARCH_WORDS: [&str; 4] = ["answer", "note", "question", "proposal"];

/// `Architect (?:answer|note|question|proposal):` at `i`.
fn arch_label_at(t: &[char], i: usize) -> bool {
    let Some(g) = lit_end(t, i, "Architect ") else {
        return false;
    };
    ARCH_WORDS
        .iter()
        .any(|w| lit_end(t, g, w).is_some_and(|e| lit_at(t, e, ":")))
}

/// `ARCH_LABEL.match(lead)`: `\s*` then an Architect label.
pub(crate) fn arch_label(t: &[char]) -> bool {
    arch_label_at(t, skip_space(t, 0))
}

/// `NEXT_LABEL.match(rest, pos)`.
pub(crate) fn next_label(t: &[char], i: usize) -> bool {
    arch_label_at(t, i) || lit_at(t, i, "User ruling (") || lit_at(t, i, "User instruction (")
}

/// `QUOTE.match(seg, pos)`: `\s*"([^"\n]+)"`; (group, end).
pub(crate) fn quote(t: &[char], pos: usize) -> Option<(String, usize)> {
    let s = skip_space(t, pos);
    if t.get(s) != Some(&'"') {
        return None;
    }
    let mut k = s + 1;
    while k < t.len() && t[k] != '"' && t[k] != '\n' {
        k += 1;
    }
    (k > s + 1 && t.get(k) == Some(&'"')).then(|| (t[s + 1..k].iter().collect(), k + 1))
}

/// `JOIN.match(seg, pos)`: `\s*(?:…|\.\.\.)?\s*(?=")`; its end.
pub(crate) fn join(t: &[char], pos: usize) -> Option<usize> {
    let s = skip_space(t, pos);
    if t.get(s) == Some(&'"') {
        return Some(s);
    }
    let q = lit_end(t, s, "…").or_else(|| lit_end(t, s, "..."))?;
    let r = skip_space(t, q);
    (t.get(r) == Some(&'"')).then_some(r)
}

/// `CITE.match(seg, pos)`: `\s*\(owner turn: ([^()\n]{1,80})\)`; (group, end).
pub(crate) fn cite(t: &[char], pos: usize) -> Option<(String, usize)> {
    let s = skip_space(t, pos);
    let g = lit_end(t, s, "(owner turn: ")?;
    let close = paren_run(t, g, 80)?;
    Some((t[g..close].iter().collect(), close + 1))
}

/// `TAIL.match(rest).end()`: `[\s.;,-]*`.
pub(crate) fn tail(t: &[char]) -> usize {
    let mut k = 0;
    while k < t.len() && (is_space(t[k]) || matches!(t[k], '.' | ';' | ',' | '-')) {
        k += 1;
    }
    k
}

/// `PALACE.match(cite)`: `^palace\b`, `re.I`.
pub(crate) fn palace(t: &[char]) -> bool {
    ci_end(t, 0, "palace").is_some_and(|e| boundary(t, e))
}

/// `CHAT.match(cite)`: `^chat (\d{4}-\d{2}-\d{2}T\d{2}:\d{2}(?::\d{2})?Z)$` (`\d` is Unicode).
pub(crate) fn chat(t: &[char]) -> bool {
    let Some(g) = lit_end(t, 0, "chat ") else {
        return false;
    };
    let digits = |k: usize, n: usize| (k..k + n).all(|j| t.get(j).is_some_and(|c| is_digit(*c)));
    let at = |k: usize, c: char| t.get(k) == Some(&c);
    let base = digits(g, 4)
        && at(g + 4, '-')
        && digits(g + 5, 2)
        && at(g + 7, '-')
        && digits(g + 8, 2)
        && at(g + 10, 'T')
        && digits(g + 11, 2)
        && at(g + 13, ':')
        && digits(g + 14, 2);
    if !base {
        return false;
    }
    let k = g + 16;
    let end = if at(k, ':') && digits(k + 1, 2) && at(k + 3, 'Z') {
        k + 4
    } else if at(k, 'Z') {
        k + 1
    } else {
        return false;
    };
    // `$` also matches before one final newline.
    end == t.len() || (end + 1 == t.len() && t[end] == '\n')
}

/// `[A-Za-z0-9][A-Za-z0-9_.-]{0,79}`, whole.
fn local_id(t: &[char]) -> bool {
    !t.is_empty()
        && t.len() <= 80
        && t[0].is_ascii_alphanumeric()
        && t[1..]
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(*c, '_' | '.' | '-'))
}

/// `S[0-9a-f]{2}:` at the start of `t`.
fn hex_sid(t: &[char]) -> bool {
    let hex = |c: &char| c.is_ascii_digit() || ('a'..='f').contains(c);
    t.len() >= 4 && t[0] == 'S' && hex(&t[1]) && hex(&t[2]) && t[3] == ':'
}

/// `DASH.match(cite).group(1)`:
/// `^dashboard ((?:S[0-9a-f]{2}:)?[A-Za-z0-9][A-Za-z0-9_.-]{0,79})$`.
pub(crate) fn dash(t: &[char]) -> Option<String> {
    let g = lit_end(t, 0, "dashboard ")?;
    let mut r = &t[g..];
    if r.last() == Some(&'\n') {
        r = &r[..r.len() - 1];
    }
    let ok = (hex_sid(r) && local_id(&r[4..])) || local_id(r);
    ok.then(|| r.iter().collect())
}

/// A capitalised name word (`_name_word`): `NAME_WORD.fullmatch` and every
/// `.`/`'`/`-` part starting upper-case.
pub(crate) fn name_word(w: &[char]) -> bool {
    let letter = |c: char| is_word(c) && !is_digit(c) && c != '_';
    let shape = w.first().is_some_and(|c| letter(*c))
        && w.iter()
            .all(|c| letter(*c) || matches!(*c, '.' | '\'' | '-'));
    shape
        && w.split(|c: &char| matches!(*c, '.' | '\'' | '-'))
            .filter(|p| !p.is_empty())
            .all(|p| p[0].is_uppercase())
}

/// The fixed provenance words `REF_TOKEN` accepts.
const REF_WORDS: [&str; 14] = [
    "superseded",
    "expired",
    "dash",
    "dashboard",
    "chat",
    "voice",
    "typed",
    "direct",
    "verbatim",
    "answered",
    "relayed",
    "reported",
    "amended",
    "re-relay",
];

/// `n` Unicode digits at `k`.
fn digits_at(t: &[char], k: usize, n: usize) -> bool {
    (k..k + n).all(|j| t.get(j).is_some_and(|c| is_digit(*c)))
}

/// `~?\d{2}:\d[\dx](?::\d{2})?Z`, whole.
fn ref_time(t: &[char]) -> bool {
    let s = usize::from(t.first() == Some(&'~'));
    let head = digits_at(t, s, 2)
        && t.get(s + 2) == Some(&':')
        && digits_at(t, s + 3, 1)
        && t.get(s + 4).is_some_and(|c| is_digit(*c) || *c == 'x');
    head && ((t.len() == s + 6 && t[s + 5] == 'Z')
        || (t.len() == s + 9 && t[s + 5] == ':' && digits_at(t, s + 6, 2) && t[s + 8] == 'Z'))
}

/// `\d{4}-\d{2}-\d{2}(?:T\d{2}:\d{2}(?::\d{2})?Z)?` or `\d{2}-\d{2}`, whole.
fn ref_date(t: &[char]) -> bool {
    if t.len() == 5 {
        return digits_at(t, 0, 2) && t[2] == '-' && digits_at(t, 3, 2);
    }
    let day = digits_at(t, 0, 4)
        && t.get(4) == Some(&'-')
        && digits_at(t, 5, 2)
        && t.get(7) == Some(&'-')
        && digits_at(t, 8, 2);
    if !day {
        return false;
    }
    if t.len() == 10 {
        return true;
    }
    let time = t.get(10) == Some(&'T')
        && digits_at(t, 11, 2)
        && t.get(13) == Some(&':')
        && digits_at(t, 14, 2);
    time && ((t.len() == 17 && t[16] == 'Z')
        || (t.len() == 20 && t[16] == ':' && digits_at(t, 17, 2) && t[19] == 'Z'))
}

/// `[0-9a-f]{2}` holding an ASCII digit (the `(?=[0-9a-f]?\d)` look-ahead).
fn hex2_digit(a: char, b: char) -> bool {
    let hex = |c: char| c.is_ascii_digit() || ('a'..='f').contains(&c);
    hex(a) && hex(b) && (a.is_ascii_digit() || b.is_ascii_digit())
}

/// `[A-Z](?=[0-9a-f]?\d)[0-9a-f]{2}`, whole.
fn ref_core(t: &[char]) -> bool {
    t.len() == 3 && t[0].is_ascii_uppercase() && hex2_digit(t[1], t[2])
}

/// The record-id alternatives of `REF_TOKEN`, whole.
fn ref_id(t: &[char]) -> bool {
    if ref_core(t) {
        return true;
    }
    if t.len() >= 4 && t[0] == 'S' && hex2_digit(t[1], t[2]) && t[3] == ':' && ref_core(&t[4..]) {
        return true;
    }
    for n in 2..=4 {
        if t.len() > n
            && t[..n].iter().all(char::is_ascii_lowercase)
            && t[n] == '-'
            && ref_core(&t[n + 1..])
        {
            return true;
        }
    }
    // `(?:ar|mu)-[A-Z][0-9a-f]{2}`: the digit-free record ids.
    let hex = |c: char| c.is_ascii_digit() || ('a'..='f').contains(&c);
    t.len() == 6
        && (lit_at(t, 0, "ar-") || lit_at(t, 0, "mu-"))
        && t[3].is_ascii_uppercase()
        && hex(t[4])
        && hex(t[5])
}

/// `REF_TOKEN.fullmatch(tok)`.
pub(crate) fn ref_token(t: &[char]) -> bool {
    if ref_time(t) || ref_date(t) || ref_id(t) {
        return true;
    }
    if t.len() >= 2 && t[0] == '#' && digits_at(t, 1, t.len() - 1) {
        return true;
    }
    let s: String = t.iter().collect();
    REF_WORDS.contains(&s.as_str())
}

/// `re.split(r"[,;/+\s]+", slot)` with the empty parts dropped.
pub(crate) fn slot_tokens(slot: &str) -> Vec<Vec<char>> {
    let mut out = Vec::new();
    let mut cur: Vec<char> = Vec::new();
    for c in slot.chars() {
        if is_space(c) || matches!(c, ',' | ';' | '/' | '+') {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(c);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// `owner_slot_ok(slot)`: the owner's name (at most three name words, a
/// `via` target included) and reference tokens only.
pub(crate) fn owner_slot_ok(slot: &str) -> bool {
    let toks = slot_tokens(slot);
    let via: Vec<char> = "via".chars().collect();
    let (mut names, mut i) = (0usize, 0usize);
    while i < toks.len() {
        if toks[i] == via && i + 1 < toks.len() && name_word(&toks[i + 1]) {
            names += 1;
            i += 2;
            continue;
        }
        if ref_token(&toks[i]) {
            // a reference token
        } else if name_word(&toks[i]) {
            names += 1;
        } else {
            return false;
        }
        i += 1;
    }
    !toks.is_empty() && names <= 3
}
