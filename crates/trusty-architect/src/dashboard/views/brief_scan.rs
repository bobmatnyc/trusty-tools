//! The regular expressions of `brief_views.py` and `dashboard_media.py`,
//! matched by hand in one forward pass.
//!
//! Why: brief bodies, item documents and media file names are text anyone
//! with write access to a checkout controls, and Python's backtracking `re`
//! has no work bound: `^#\s+(.+?)\s*$` is quadratic on a heading line of
//! spaces. The crate takes no `regex` dependency (#9171 A1), and
//! [`super::pyre`] has no anchors or `re.M`.
//! What: each function returns what its pattern returns in Python (same
//! spans, Python's Unicode `\s`, `\w` and `\d`), in time linear in the
//! input, so no budget is needed and nothing can hang (the brief-id rules in
//! `writers::brief_ids::text` take the same approach).
//! Test: `briefs_matches_python_goldens` (tests/views_parity.rs) and the
//! unit tests below.
// #12299: W4b slice 4.

use crate::pystr::{digit_value, is_digit, is_space, is_word};
use crate::writers::brief_ids::grammar::is_id_token;

/// `re.search(r"^#\s+(.+?)\s*$", text, re.M).group(1)`.
///
/// `\s` also matches `\n`, so the whitespace after `#` may run over blank
/// lines; the group is the rest of the line it reaches, trailing whitespace
/// dropped. When that whitespace runs to the end of the text, `\s+` gives
/// back one character that is not `\n` and the group is that character.
// See #12299: one pass where Python may backtrack quadratically.
pub(crate) fn h1(text: &str) -> Option<String> {
    let t: Vec<char> = text.chars().collect();
    let n = t.len();
    let mut s = 0;
    while s < n {
        if t[s] == '#' {
            let mut p = s + 1;
            while p < n && is_space(t[p]) {
                p += 1;
            }
            if p > s + 1 {
                if p < n {
                    let line_end = t[p..].iter().position(|c| *c == '\n').map_or(n, |i| p + i);
                    let mut e = line_end;
                    while e > p + 1 && is_space(t[e - 1]) {
                        e -= 1;
                    }
                    return Some(t[p..e].iter().collect());
                }
                if let Some(k) = (s + 2..n).rev().find(|k| t[*k] != '\n') {
                    return Some(t[k].to_string());
                }
            }
        }
        match t[s..].iter().position(|c| *c == '\n') {
            Some(i) => s += i + 1,
            None => break,
        }
    }
    None
}

/// `OWNER_MARK_RE.match(line)`: `<!-- for-owner -->` alone on the line.
pub(crate) fn owner_mark(line: &str) -> bool {
    let tail = |r: &str| r.chars().all(is_space);
    line.strip_prefix("<!--")
        .map(|r| r.trim_start_matches(is_space))
        .and_then(|r| r.strip_prefix("for-owner"))
        .map(|r| r.trim_start_matches(is_space))
        .and_then(|r| r.strip_prefix("-->"))
        .is_some_and(tail)
}

/// `ID_RE.findall(REPLACES_RE.match(line).group(1))`, empty without a match.
///
/// The group runs from after `replaces:` to the last `-->` that only
/// whitespace follows; whitespace at its ends cannot change a `\b`.
pub(crate) fn replaces_ids(line: &str) -> Vec<String> {
    let Some(rest) = line
        .strip_prefix("<!--")
        .map(|r| r.trim_start_matches(is_space))
        .and_then(|r| r.strip_prefix("replaces:"))
    else {
        return Vec::new();
    };
    let body = rest.trim_end_matches(is_space);
    match body.strip_suffix("-->") {
        Some(group) => ids(group),
        None => Vec::new(),
    }
}

/// `ID_RE.findall(text)`: every `\b` + `brief_ids.ID_PATTERN` + `\b`, left to right.
///
/// A token is `MB` / `MR` and four base-34 digits, or `B` and four hex
/// digits ([`is_id_token`]); a word character on either side rejects it.
// #12294: the 2b2096bf06 `ID_RE` reads base-34 `MB` and `MR` ids, not only `M?B` + hex.
pub(crate) fn ids(text: &str) -> Vec<String> {
    let t: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < t.len() {
        let len = match t[i] {
            'M' => 6,
            'B' => 5,
            _ => 0,
        };
        let end = i + len;
        let hit = len > 0
            && end <= t.len()
            && (i == 0 || !is_word(t[i - 1]))
            && !t.get(end).is_some_and(|c| is_word(*c))
            && is_id_token(&t[i..end].iter().collect::<String>());
        if hit {
            out.push(t[i..end].iter().collect());
            i = end;
        } else {
            i += 1;
        }
    }
    out
}

/// `PATH_RE.findall(text)`: what follows each `briefs/` up to a space,
/// quote, backtick, `)`, `]`, `>`, `,`, `;` or backslash.
pub(crate) fn brief_paths(text: &str) -> Vec<String> {
    let stop = |c: char| is_space(c) || "\"'`)]>,;\\".contains(c);
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find("briefs/") {
        let after = &rest[i + "briefs/".len()..];
        let len = after.find(stop).unwrap_or(after.len());
        if len == 0 {
            rest = &rest[i + 1..];
            continue;
        }
        out.push(after[..len].to_owned());
        rest = &after[len..];
    }
    out
}

/// `re.match(r"^(\d{4}-\d{2}-\d{2})", name).group(1)` (`DATE_RE`, `_DATE`).
pub(crate) fn date_prefix(name: &str) -> Option<String> {
    let c: Vec<char> = name.chars().take(10).collect();
    let ok = c.len() == 10
        && c.iter().enumerate().all(|(i, ch)| {
            if i == 4 || i == 7 {
                *ch == '-'
            } else {
                is_digit(*ch)
            }
        });
    ok.then(|| c.iter().collect())
}

/// `MORNING_RE.match(name)`: a dated `morning-brief` file name.
pub(crate) fn morning(name: &str) -> bool {
    date_prefix(name).is_some()
        && name
            .chars()
            .skip(10)
            .collect::<String>()
            .starts_with("-morning-brief")
}

/// `_MERMAID.search(text)`: a line opening with ```` ``` ````, whitespace
/// (newlines too) and the word `mermaid`.
pub(crate) fn mermaid(text: &str) -> bool {
    let mut start = 0;
    loop {
        let line = &text[start..];
        if let Some(after) = line.strip_prefix("```") {
            let rest = after.trim_start_matches(is_space);
            if let Some(tail) = rest.strip_prefix("mermaid")
                && !tail.chars().next().is_some_and(is_word)
            {
                return true;
            }
        }
        match line.find('\n') {
            Some(i) => start += i + 1,
            None => return false,
        }
    }
}

/// `os.path.splitext(name)[1]`: from the last dot, unless only dots
/// precede it.
pub(crate) fn splitext_ext(name: &str) -> &str {
    let base_at = name.rfind('/').map_or(0, |i| i + 1);
    match name.rfind('.') {
        Some(dot) if dot > base_at && name[base_at..dot].chars().any(|c| c != '.') => &name[dot..],
        _ => "",
    }
}

/// `str.lower()` (full Unicode lower-casing, as Python's).
pub(crate) fn lower(s: &str) -> String {
    s.to_lowercase()
}

/// Why: `brief_ids.number(bid)` reads a `B`-led or all-hex tail as
/// `int(bid[-4:], 16)`, and a row can give a brief any id string.
/// What: Python's `int(s, 16)` over the last four characters: whitespace
/// around, a sign, an optional `0x`, single underscores between digits,
/// Unicode decimal digits; `Err(message)` is the `ValueError` text.
/// Test: `int16_reads_what_python_reads`.
pub(crate) fn int16_tail(s: &str) -> Result<i64, String> {
    let tail: String = {
        let c: Vec<char> = s.chars().collect();
        c[c.len().saturating_sub(4)..].iter().collect()
    };
    let bad = || {
        format!(
            "invalid literal for int() with base 16: {}",
            crate::pystr::py_repr(&tail)
        )
    };
    let body = tail.trim_matches(is_space);
    let (neg, body) = match body.chars().next() {
        Some('-') => (true, &body[1..]),
        Some('+') => (false, &body[1..]),
        _ => (false, body),
    };
    let (body, after_prefix) = match body.get(..2) {
        Some("0x" | "0X") => (&body[2..], true),
        _ => (body, false),
    };
    let mut n: i64 = 0;
    let mut digits = 0;
    let mut prev_us = !after_prefix;
    for c in body.chars() {
        if c == '_' {
            if prev_us {
                return Err(bad());
            }
            prev_us = true;
            continue;
        }
        let v = c
            .to_digit(16)
            .filter(|_| c.is_ascii())
            .or_else(|| digit_value(c))
            .ok_or_else(bad)?;
        n = n * 16 + i64::from(v);
        digits += 1;
        prev_us = false;
    }
    if digits == 0 || prev_us {
        return Err(bad());
    }
    Ok(if neg { -n } else { n })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn h1_crosses_blank_lines_and_strips_the_tail() {
        assert_eq!(h1("x\n#  Title  \t\nrest").as_deref(), Some("Title"));
        assert_eq!(h1("#\n\nnext line \n").as_deref(), Some("next line"));
        assert_eq!(h1("## no\n#x\n# yes").as_deref(), Some("yes"));
        assert_eq!(h1("# \n "), Some(" ".into()));
        assert_eq!(h1("#\n\n"), None);
        let spaces = format!("# a{}b", " ".repeat(200_000));
        assert!(h1(&spaces).is_some_and(|g| g.ends_with('b')));
    }

    #[test]
    fn ids_respect_word_boundaries() {
        assert_eq!(
            ids("MB0a1f, B1234 xB1234 B12345 MBffff_"),
            ["MB0a1f", "B1234"]
        );
        assert_eq!(ids("éB0000 (MB00ff)"), ["MB00ff"]);
        // #12294: base-34 MB and MR read; a bare B stays hex; `l` and `o` are not digits.
        assert_eq!(
            ids("MB000g MRzzzz B000g MB00lo xMR0001 MR0001."),
            ["MB000g", "MRzzzz", "MR0001"]
        );
    }

    #[test]
    fn replaces_and_owner_lines() {
        assert_eq!(
            replaces_ids("<!-- replaces: MB0001, B0002 -->  "),
            ["MB0001", "B0002"]
        );
        assert!(replaces_ids("<!-- replaces: MB0001 --> x").is_empty());
        assert!(owner_mark("<!--for-owner-->"));
        assert!(!owner_mark("<!-- for-owner --> x"));
    }

    #[test]
    fn int16_reads_what_python_reads() {
        assert_eq!(int16_tail("MB00ff"), Ok(255));
        assert_eq!(int16_tail("x0x1f"), Ok(31));
        assert_eq!(int16_tail("a_bc"), Ok(0xabc));
        assert!(int16_tail("custom").is_err());
        assert!(int16_tail("_abc").is_err());
    }

    #[test]
    fn paths_dates_and_extensions() {
        assert_eq!(
            brief_paths("see briefs/a.md, briefs/ x briefs/b/c)"),
            ["a.md", "b/c"]
        );
        assert_eq!(date_prefix("2025-12-02-x").as_deref(), Some("2025-12-02"));
        assert!(morning("2025-12-02-morning-brief.md"));
        assert_eq!(splitext_ext("..png"), "");
        assert_eq!(splitext_ext("a.b.PNG"), ".PNG");
        assert!(mermaid("x\n```\n  mermaid\n"));
        assert!(!mermaid("```mermaidx"));
    }
}
