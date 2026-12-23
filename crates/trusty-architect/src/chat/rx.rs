//! Hand-written matchers for the chat scripts' `re` patterns.
//!
//! Why: the crate takes no `regex` dependency (#9171 A1), and the scripts'
//! patterns lean on look-behind, back-references and lazy repeats that only
//! a backtracking engine gives; each matcher here reproduces one pattern's
//! Python match over a `&[char]` (code points, as Python indexes a `str`).
//! What: look-around helpers, literal search, and the id patterns shared by
//! `chat_thread.py` and `chat_turns.py`.
//! Test: `chat_transcript_matches_python`, `chat_turns_match_python`.

use crate::pystr::{is_digit, is_word};

/// The characters of `s`.
pub(crate) fn chars(s: &str) -> Vec<char> {
    s.chars().collect()
}

/// A slice of characters as a `String`.
pub(crate) fn st(c: &[char]) -> String {
    c.iter().collect()
}

/// True when `lit` occurs at `i`.
pub(crate) fn at(c: &[char], i: usize, lit: &str) -> bool {
    (i..).zip(lit.chars()).all(|(j, l)| c.get(j) == Some(&l))
}

/// The first index `>= from` where `lit` occurs.
pub(crate) fn find(c: &[char], from: usize, lit: &str) -> Option<usize> {
    (from..c.len()).find(|&i| at(c, i, lit))
}

/// `(?<![\w<extra>])` at `i`.
pub(crate) fn free_before(c: &[char], i: usize, extra: &str) -> bool {
    i == 0 || !(is_word(c[i - 1]) || extra.contains(c[i - 1]))
}

/// `(?![\w<extra>])` at `j`.
pub(crate) fn free_after(c: &[char], j: usize, extra: &str) -> bool {
    c.get(j)
        .is_none_or(|x| !(is_word(*x) || extra.contains(*x)))
}

/// `[0-9a-z]`.
pub(crate) fn lower_alnum(x: char) -> bool {
    x.is_ascii_digit() || x.is_ascii_lowercase()
}

/// `[0-9a-km-np-z]`: an ids36 digit.
pub(crate) fn id36(x: char) -> bool {
    lower_alnum(x) && x != 'l' && x != 'o'
}

/// `(?<![\w-])[GPADTSQB][0-9a-z]{2}(?![\w-])` at `i`: the end.
pub(crate) fn dash_id(c: &[char], i: usize) -> Option<usize> {
    let ok = free_before(c, i, "-")
        && c.get(i).is_some_and(|x| "GPADTSQB".contains(*x))
        && c.get(i + 1).is_some_and(|x| lower_alnum(*x))
        && c.get(i + 2).is_some_and(|x| lower_alnum(*x))
        && free_after(c, i + 3, "-");
    ok.then_some(i + 3)
}

/// `(?<![\w-])a<second>-[GDAT][0-9a-z]{2}(?:@\d{4})?(?![\w-])` at `i`, where
/// `second` lists the letters allowed after `a` (`i` or `ir`) and `at_suffix`
/// says whether the `@\d{4}` suffix is in the pattern: the end.
pub(crate) fn il_id(c: &[char], i: usize, second: &str, at_suffix: bool) -> Option<usize> {
    let head = free_before(c, i, "-")
        && c.get(i) == Some(&'a')
        && c.get(i + 1).is_some_and(|x| second.contains(*x))
        && c.get(i + 2) == Some(&'-')
        && c.get(i + 3).is_some_and(|x| "GDAT".contains(*x))
        && c.get(i + 4).is_some_and(|x| lower_alnum(*x))
        && c.get(i + 5).is_some_and(|x| lower_alnum(*x));
    if !head {
        return None;
    }
    let end = i + 6;
    let suffix = at_suffix
        && c.get(end) == Some(&'@')
        && (1..=4).all(|k| c.get(end + k).is_some_and(|x| is_digit(*x)))
        && free_after(c, end + 5, "-");
    if suffix {
        return Some(end + 5);
    }
    free_after(c, end, "-").then_some(end)
}

/// Every non-overlapping match of `m` (which returns a match's end) scanned
/// left to right, as `re.finditer` does: `(start, end)`.
pub(crate) fn find_all(
    c: &[char],
    m: impl Fn(&[char], usize) -> Option<usize>,
) -> Vec<(usize, usize)> {
    let (mut out, mut i) = (Vec::new(), 0);
    while i < c.len() {
        match m(c, i) {
            Some(e) if e > i => {
                out.push((i, e));
                i = e;
            }
            _ => i += 1,
        }
    }
    out
}

/// `PATTERN.sub("", text)` for `open.*?close` (with `re.S`).
pub(crate) fn cut_spans(text: &str, open: &str, close: &str) -> String {
    let c = chars(text);
    let (mut out, mut i) = (String::new(), 0);
    while i < c.len() {
        if at(&c, i, open)
            && let Some(j) = find(&c, i + open.chars().count(), close)
        {
            i = j + close.chars().count();
            continue;
        }
        out.push(c[i]);
        i += 1;
    }
    out
}
