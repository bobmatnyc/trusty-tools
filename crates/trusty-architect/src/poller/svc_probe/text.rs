//! The log-line text rules of `svc_probe.py` (#12294 C4a): `ANSI`, `STAMP`,
//! `LEVEL`, `HEXID`, `normalise`, `level_of` and `hash_str`, without a regex
//! engine.
//!
//! Why: a log class is a line with its time, colour codes, numbers and ids
//! stripped; the class text is the alert's fingerprint input, so it must be
//! byte-identical to the script's.
//! What: each pattern is matched by hand with Python's Unicode `\d`, `\w`
//! and `\s` ([`crate::pystr`]).
//! Test: `svc_probe_matches_the_freeze_goldens`.

use crate::pystr::{is_digit, is_space, is_word};

/// `ANSI.sub("", s)`: drops every `ESC [ <digits or ;> <letter>`.
pub(crate) fn strip_ansi(s: &str) -> String {
    let c: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < c.len() {
        if c[i] == '\x1b' && c.get(i + 1) == Some(&'[') {
            let mut j = i + 2;
            while j < c.len() && (c[j].is_ascii_digit() || c[j] == ';') {
                j += 1;
            }
            if j < c.len() && c[j].is_ascii_alphabetic() {
                i = j + 1;
                continue;
            }
        }
        out.push(c[i]);
        i += 1;
    }
    out
}

/// `n` characters of `\d` at `i`.
fn digits(c: &[char], i: usize, n: usize) -> bool {
    (i..i + n).all(|k| c.get(k).is_some_and(|x| is_digit(*x)))
}

/// The end of `\d{4}-\d\d-\d\d[T ]\d\d:\d\d:\d\d(\.\d+)?Z?` at `i`.
fn iso_stamp(c: &[char], i: usize) -> Option<usize> {
    let at = |k: usize, want: &[char]| c.get(i + k).is_some_and(|x| want.contains(x));
    let ok = digits(c, i, 4)
        && at(4, &['-'])
        && digits(c, i + 5, 2)
        && at(7, &['-'])
        && digits(c, i + 8, 2)
        && at(10, &['T', ' '])
        && digits(c, i + 11, 2)
        && at(13, &[':'])
        && digits(c, i + 14, 2)
        && at(16, &[':'])
        && digits(c, i + 17, 2);
    if !ok {
        return None;
    }
    let mut j = i + 19;
    if c.get(j) == Some(&'.') && c.get(j + 1).is_some_and(|x| is_digit(*x)) {
        j += 1;
        while c.get(j).is_some_and(|x| is_digit(*x)) {
            j += 1;
        }
    }
    if c.get(j) == Some(&'Z') {
        j += 1;
    }
    Some(j)
}

/// The end of `\d\d/\w{3}/\d{4} \d\d:\d\d:\d\d` at `i`.
fn clf_stamp(c: &[char], i: usize) -> Option<usize> {
    let at = |k: usize, want: char| c.get(i + k) == Some(&want);
    let word3 = (3..6).all(|k| c.get(i + k).is_some_and(|x| is_word(*x)));
    let ok = digits(c, i, 2)
        && at(2, '/')
        && word3
        && at(6, '/')
        && digits(c, i + 7, 4)
        && at(11, ' ')
        && digits(c, i + 12, 2)
        && at(14, ':')
        && digits(c, i + 15, 2)
        && at(17, ':')
        && digits(c, i + 18, 2);
    ok.then_some(i + 20)
}

/// `STAMP.sub("", s)`: a leading time (and the spaces round it) removed.
fn strip_stamp(c: &[char]) -> &[char] {
    let mut i = 0;
    while c.get(i).is_some_and(|x| is_space(*x)) {
        i += 1;
    }
    let Some(mut j) = iso_stamp(c, i).or_else(|| clf_stamp(c, i)) else {
        return c;
    };
    while c.get(j).is_some_and(|x| is_space(*x)) {
        j += 1;
    }
    &c[j..]
}

/// `HEXID.sub("ID", s)` then `re.sub(r"\d+", "N", s)`.
fn ids_and_numbers(c: &[char]) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < c.len() {
        if is_word(c[i]) && (i == 0 || !is_word(c[i - 1])) {
            let end = (i..c.len()).find(|&k| !is_word(c[k])).unwrap_or(c.len());
            let hex = c[i..end].iter().all(|x| matches!(x, '0'..='9' | 'a'..='f'));
            if hex && end - i >= 8 {
                out.push_str("ID");
                i = end;
                continue;
            }
        }
        if is_digit(c[i]) {
            out.push('N');
            while i < c.len() && is_digit(c[i]) {
                i += 1;
            }
            continue;
        }
        out.push(c[i]);
        i += 1;
    }
    out
}

/// `normalise(line)`: the class of a log line, at most 200 characters.
pub(crate) fn normalise(line: &str) -> String {
    let s = strip_ansi(line);
    let s: Vec<char> = crate::pystr::rstrip(&s).chars().collect();
    ids_and_numbers(strip_stamp(&s)).chars().take(200).collect()
}

/// The level words, in the pattern's alternation order.
const LEVELS: [&str; 7] = [
    "ERROR", "FATAL", "PANIC", "WARN", "WARNING", "INFO", "DEBUG",
];

/// `level_of(line)`: the first level word in the line's first 80 characters
/// (colour codes removed), `""` when none.
pub(crate) fn level_of(line: &str) -> &'static str {
    let c: Vec<char> = strip_ansi(line).chars().take(80).collect();
    for i in 0..c.len() {
        if i > 0 && is_word(c[i - 1]) {
            continue;
        }
        for lv in LEVELS {
            let n = lv.chars().count();
            let hit = c.len() >= i + n && c[i..i + n].iter().copied().eq(lv.chars());
            if hit && c.get(i + n).is_none_or(|x| !is_word(*x)) {
                return lv;
            }
        }
    }
    ""
}

/// `hash_str(s)`: djb2 over code points, kept to 32 bits.
pub(crate) fn hash_str(s: &str) -> u32 {
    s.chars().fold(5381u32, |h, ch| {
        h.wrapping_mul(33).wrapping_add(u32::from(ch))
    })
}
