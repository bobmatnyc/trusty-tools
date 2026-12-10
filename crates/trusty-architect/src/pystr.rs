//! Python `str` and `re` character semantics the ported scripts rely on.
//!
//! Why: the A2 ports must give byte-identical output to the prototype Python
//! (#9171). Rust's `lines`, `trim` and `split_whitespace` disagree with
//! Python's `splitlines`, `strip` and `split` on several characters, and the
//! crate takes no `regex` dependency, so the scripts' patterns are matched by
//! hand on top of these classes.
//! What: Python's whitespace (`str.isspace`, `re` `\s`), word (`\w`) and
//! decimal (`\d`, every Unicode `Nd` digit) classes, `splitlines`, the strip
//! family, `split()` with no separator, and `re.IGNORECASE` comparison against
//! ASCII patterns.
//! Test: `splitlines_matches_python_boundaries`, `strip_uses_python_space`,
//! `is_digit_matches_python_re_digit_for_every_code_point`,
//! `is_word_rejects_combining_marks_as_python_does`.

use crate::decimal_table::DIGIT_ZEROS;
use crate::word_table::WORD_RANGES;

/// Python `str.isspace` for one character (also `re`'s `\s` on `str`).
pub(crate) fn is_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// Python's `repr()` of a `str`, for messages the prototype formats with `!r`.
///
/// Single quotes unless the text holds `'` and no `"`; backslash, the chosen
/// quote, `\n`, `\r`, `\t` and other C0/DEL controls escaped as Python does.
/// Non-printable non-ASCII characters are kept as-is (Python would escape
/// some); the poller only formats tmux session names here.
pub(crate) fn py_repr(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if c < ' ' || c == '\u{7f}' => out.push_str(&format!("\\x{:02x}", u32::from(c))),
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// `re`'s `\w` on `str`: a letter, a number, or `_`.
///
/// Why: Rust's `is_alphanumeric` also admits Other_Alphabetic combining marks
/// (U+064E ARABIC FATHA) that Python's `\w` rejects, which changed
/// `content_hash` for `*` or `_` next to such a mark (#12279).
/// What: ASCII by hand, else a binary search over `WORD_RANGES`, the
/// generated table of Python's `\w` ranges.
/// Test: `is_word_rejects_combining_marks_as_python_does`.
pub(crate) fn is_word(c: char) -> bool {
    if c.is_ascii() {
        return c == '_' || c.is_ascii_alphanumeric();
    }
    let cp = u32::from(c);
    WORD_RANGES
        .partition_point(|[lo, _]| *lo <= cp)
        .checked_sub(1)
        .is_some_and(|i| cp <= WORD_RANGES[i][1])
}

/// `re`'s `\d` on `str`: any Unicode decimal digit (`Nd`).
///
/// Why: the parity claim covers non-ASCII digits too (#9171, Architect ruling
/// Q6): Python reads `ctx` followed by Arabic-Indic four-seven `%` as 47.
/// What: a binary search over `DIGIT_ZEROS`, the generated table of the first
/// code point of every ten-digit run.
/// Test: `is_digit_matches_python_re_digit_for_every_code_point`.
pub(crate) fn is_digit(c: char) -> bool {
    digit_value(c).is_some()
}

/// The value (0-9) of a `\d` character, as Python's `int()` reads it.
pub(crate) fn digit_value(c: char) -> Option<u32> {
    let cp = u32::from(c);
    let idx = DIGIT_ZEROS.partition_point(|z| *z <= cp).checked_sub(1)?;
    let offset = cp - DIGIT_ZEROS[idx];
    (offset < 10).then_some(offset)
}

/// Python `int(s)` for a run of `\d` characters; `None` past `u64` or on a
/// character that is not a digit.
pub(crate) fn parse_digits(s: &[char]) -> Option<u64> {
    s.iter().try_fold(0u64, |acc, c| {
        acc.checked_mul(10)?
            .checked_add(u64::from(digit_value(*c)?))
    })
}

/// `s` with every `\d` character replaced by its ASCII digit, so Rust's
/// number parsers read it the way Python's `int()` and `float()` do.
pub(crate) fn ascii_digits(s: &str) -> String {
    s.chars()
        .map(|c| match digit_value(c) {
            Some(d) => char::from(b'0' + d as u8),
            None => c,
        })
        .collect()
}

/// Python `str.splitlines()` with no `keepends`.
pub(crate) fn splitlines(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let boundary = matches!(
            c,
            '\n' | '\r'
                | '\u{0b}'
                | '\u{0c}'
                | '\u{1c}'
                | '\u{1d}'
                | '\u{1e}'
                | '\u{85}'
                | '\u{2028}'
                | '\u{2029}'
        );
        if !boundary {
            continue;
        }
        out.push(&text[start..i]);
        let mut end = i + c.len_utf8();
        if c == '\r' && chars.peek().map(|&(_, n)| n) == Some('\n') {
            chars.next();
            end += 1;
        }
        start = end;
    }
    if start < text.len() {
        out.push(&text[start..]);
    }
    out
}

/// Python `str.strip()`.
pub(crate) fn strip(s: &str) -> &str {
    s.trim_matches(is_space)
}

/// Python `str.lstrip()`.
pub(crate) fn lstrip(s: &str) -> &str {
    s.trim_start_matches(is_space)
}

/// Python `str.rstrip()`.
pub(crate) fn rstrip(s: &str) -> &str {
    s.trim_end_matches(is_space)
}

/// Python `" ".join(s.split())`: whitespace runs collapsed to one space.
pub(crate) fn collapse_space(s: &str) -> String {
    s.split(is_space)
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// One text character equals one lowercase ASCII pattern character under
/// `re.IGNORECASE` (simple case folding, plus `re`'s own fixes for `ı`, `İ`,
/// `ſ` and the Kelvin sign).
pub(crate) fn fold_eq(c: char, p: char) -> bool {
    if c == p {
        return true;
    }
    let special = match c {
        '\u{130}' | '\u{131}' => Some('i'),
        '\u{17f}' => Some('s'),
        '\u{212a}' => Some('k'),
        _ => None,
    };
    if let Some(s) = special {
        return s == p;
    }
    let mut lower = c.to_lowercase();
    lower.next() == Some(p) && lower.next().is_none()
}

/// True when `pattern` (lowercase ASCII) matches `text` at the start, caselessly.
pub(crate) fn starts_with_ci(text: &[char], pattern: &str) -> bool {
    let pat: Vec<char> = pattern.chars().collect();
    text.len() >= pat.len() && text.iter().zip(&pat).all(|(&c, &p)| fold_eq(c, p))
}

/// True when `pattern` (lowercase ASCII) occurs anywhere in `text`, caselessly.
pub(crate) fn contains_ci(text: &[char], pattern: &str) -> bool {
    (0..text.len()).any(|i| starts_with_ci(&text[i..], pattern))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn py_repr_matches_python_quoting() {
        // Expected values printed by Python 3.14 `repr()`.
        assert_eq!(py_repr("tm-api"), "'tm-api'");
        assert_eq!(py_repr("it's"), "\"it's\"");
        assert_eq!(py_repr("a\"b"), "'a\"b'");
        assert_eq!(py_repr("x\ny\u{1}\\"), "'x\\ny\\x01\\\\'");
        assert_eq!(py_repr("both'\""), "'both\\'\"'");
    }

    #[test]
    fn splitlines_matches_python_boundaries() {
        assert_eq!(splitlines(""), Vec::<&str>::new());
        assert_eq!(splitlines("a\n"), ["a"]);
        assert_eq!(splitlines("a\n\nb"), ["a", "", "b"]);
        assert_eq!(
            splitlines("a\r\nb\rc\u{2028}d\u{1e}e"),
            ["a", "b", "c", "d", "e"]
        );
        assert_eq!(splitlines("a\u{85}\u{0c}"), ["a", ""]);
    }

    /// `digits.jsonl` lists, as `[first, last]` ranges, every code point
    /// Python's `re` `\d` matches, scanned by `regen_a3.py` independently of
    /// the table `is_digit` reads.
    #[test]
    fn is_digit_matches_python_re_digit_for_every_code_point()
    -> Result<(), Box<dyn std::error::Error>> {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/a3/digits.jsonl");
        let mut ranges = Vec::new();
        for line in std::fs::read_to_string(path)?.lines() {
            let r: [u32; 2] = serde_json::from_str(line)?;
            ranges.push(r);
        }
        let python = |cp: u32| ranges.iter().any(|[lo, hi]| (*lo..=*hi).contains(&cp));
        let mut count = 0;
        for c in (0..=0x10_FFFF).filter_map(char::from_u32) {
            assert_eq!(is_digit(c), python(u32::from(c)), "U+{:04X}", u32::from(c));
            count += usize::from(is_digit(c));
        }
        assert_eq!(count, DIGIT_ZEROS.len() * 10);
        assert_eq!(parse_digits(&['\u{664}', '\u{667}']), Some(47));
        assert_eq!(digit_value('\u{1D7FF}'), Some(9));
        Ok(())
    }

    /// #12279: U+064E ARABIC FATHA is Other_Alphabetic to Rust but not `\w`
    /// to Python, so `(?<!\w)[*_]` strips the marker after it. Expected hash
    /// from the frozen script, run from a scratch dir with a loader script:
    /// `python3 -I -B hash.py <architect>/scripts`, where `hash.py` loads
    /// `share_links.py` by path and prints `content_hash("aَ_b\n")`
    /// and `content_hash("aَ*b\n")`.
    #[test]
    fn is_word_rejects_combining_marks_as_python_does() {
        assert!(!is_word('\u{64E}'));
        assert!(is_word('\u{627}') && is_word('_') && is_word('\u{664}'));
        assert!(!is_word('-') && !is_word('\u{2500}'));
        let want = "c5070bb0329d7b094b5d7d8883f6f0666ba2db4ad2ce8ecd781b580c44931a3e";
        for text in ["a\u{64E}_b\n", "a\u{64E}*b\n"] {
            assert_eq!(
                crate::share::normalise::normalise_line(text),
                "a\u{64E}b",
                "{text:?}"
            );
            assert_eq!(crate::share::links::content_hash(text), want, "{text:?}");
        }
    }

    #[test]
    fn strip_uses_python_space() {
        assert_eq!(strip("\u{1f}\u{a0} x \u{3000}"), "x");
        assert_eq!(collapse_space(" a \u{1c} b\n\tc "), "a b c");
        assert!(contains_ci(
            &"USAGE LIMIT".chars().collect::<Vec<_>>(),
            "limit"
        ));
        assert!(contains_ci(
            &"\u{17f}ecret".chars().collect::<Vec<_>>(),
            "secret"
        ));
        assert!(!contains_ci(&"lim".chars().collect::<Vec<_>>(), "limit"));
    }
}
