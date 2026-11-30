//! `doc_sync.py`'s comparison form: one markdown or export line reduced to its text.
//!
//! Why: a link record's `base_hash` and `last_pushed_hash` hash this form
//! (`share_links.content_hash`), so a formatting-only round trip through a
//! Notion page or a Google Doc is no edit. The port must reproduce the
//! stored hashes, so every rewrite step follows the script's regexes.
//! What: [`normalise_line`] runs `doc_sync.normalise_line`'s steps in order
//! (character folding, table cells or heading/quote/list markers, links,
//! autolinks, tags, escapes, emphasis, whitespace, rules); each regex is a
//! hand-written scan with the same leftmost, non-overlapping matches.
//! [`blocks`] is `doc_sync.blocks` (fence markers and blank lines dropped).
//! Test: `share_normalise_matches_python_goldens`.

use crate::pystr::{collapse_space, is_digit, is_space, is_word, splitlines, strip};

/// `doc_sync._FOLD`: typographic characters folded to ASCII.
fn fold(c: char, out: &mut String) {
    match c {
        '\u{2018}' | '\u{2019}' => out.push('\''),
        '\u{201c}' | '\u{201d}' => out.push('"'),
        '\u{2013}' | '\u{2014}' | '\u{2022}' | '\u{2212}' => out.push('-'),
        '\u{2026}' => out.push_str("..."),
        '\u{a0}' => out.push(' '),
        '\u{200b}' | '\u{feff}' => {}
        c => out.push(c),
    }
}

/// `^:?-{1,}:?$` on a stripped table cell.
fn sep_cell(c: &str) -> bool {
    let c = c.strip_prefix(':').unwrap_or(c);
    let c = c.strip_suffix(':').unwrap_or(c);
    !c.is_empty() && c.chars().all(|x| x == '-')
}

/// Index just past a run of `\s` starting at `i`.
fn skip_space(s: &[char], mut i: usize) -> usize {
    while i < s.len() && is_space(s[i]) {
        i += 1;
    }
    i
}

/// `re.sub(r"^\s*#+\s+", "", s)`.
fn strip_heading(s: &[char]) -> Option<usize> {
    let mut i = skip_space(s, 0);
    let hashes = i;
    while i < s.len() && s[i] == '#' {
        i += 1;
    }
    let end = skip_space(s, i);
    (i > hashes && end > i).then_some(end)
}

/// `re.sub(r"^\s*>\s?", "", s)`.
fn strip_quote(s: &[char]) -> Option<usize> {
    let i = skip_space(s, 0);
    if s.get(i) != Some(&'>') {
        return None;
    }
    Some(if s.get(i + 1).is_some_and(|c| is_space(*c)) {
        i + 2
    } else {
        i + 1
    })
}

/// `_LIST.sub("", s)`: `^\s*(?:[-*+]|\d+[.)])\s+`.
fn strip_list(s: &[char]) -> Option<usize> {
    let mut i = skip_space(s, 0);
    match s.get(i) {
        Some('-' | '*' | '+') => i += 1,
        Some(c) if is_digit(*c) => {
            while i < s.len() && is_digit(s[i]) {
                i += 1;
            }
            if !matches!(s.get(i), Some('.' | ')')) {
                return None;
            }
            i += 1;
        }
        _ => return None,
    }
    let end = skip_space(s, i);
    (end > i).then_some(end)
}

/// An anchored marker strip: the index just past the marker, if present.
type Strip = fn(&[char]) -> Option<usize>;

/// One match of a scanning rewrite: (end of the match, replacement).
type Match = Option<(usize, String)>;

/// `re.sub` with a matcher tried at every index, left to right, non-overlapping.
fn sub(s: &[char], at: impl Fn(&[char], usize) -> Match) -> Vec<char> {
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        if let Some((end, rep)) = at(s, i) {
            out.extend(rep.chars());
            i = end;
        } else {
            out.push(s[i]);
            i += 1;
        }
    }
    out
}

fn find(s: &[char], from: usize, c: char) -> Option<usize> {
    (from..s.len()).find(|&j| s[j] == c)
}

/// `!?\[([^\]]*)\]\([^)]*\)` -> `\1` at `i`.
fn link_at(s: &[char], i: usize) -> Match {
    let open = if s[i] == '!' && s.get(i + 1) == Some(&'[') {
        i + 1
    } else if s[i] == '[' {
        i
    } else {
        return None;
    };
    let close = find(s, open + 1, ']')?;
    if s.get(close + 1) != Some(&'(') {
        return None;
    }
    let paren = find(s, close + 2, ')')?;
    Some((paren + 1, s[open + 1..close].iter().collect()))
}

fn starts(s: &[char], i: usize, lit: &str) -> bool {
    lit.chars()
        .enumerate()
        .all(|(k, c)| s.get(i + k) == Some(&c))
}

/// `<(https?://[^>]+)>` -> `\1` at `i`.
fn autolink_at(s: &[char], i: usize) -> Match {
    if s[i] != '<' {
        return None;
    }
    let body = if starts(s, i + 1, "https://") {
        i + 9
    } else if starts(s, i + 1, "http://") {
        i + 8
    } else {
        return None;
    };
    let close = find(s, body, '>')?;
    (close > body).then(|| (close + 1, s[i + 1..close].iter().collect()))
}

/// `</?[a-zA-Z][^>]*>` -> `` at `i`.
fn tag_at(s: &[char], i: usize) -> Match {
    if s[i] != '<' {
        return None;
    }
    let mut j = i + 1;
    if s.get(j) == Some(&'/') && s.get(j + 1).is_some_and(char::is_ascii_alphabetic) {
        j += 1;
    }
    if !s.get(j).is_some_and(char::is_ascii_alphabetic) {
        return None;
    }
    let close = find(s, j + 1, '>')?;
    Some((close + 1, String::new()))
}

/// `\\([\\`*_{}\[\]()#+\-.!|>~<])` -> `\1` at `i`.
fn escape_at(s: &[char], i: usize) -> Match {
    if s[i] != '\\' {
        return None;
    }
    let c = *s.get(i + 1)?;
    "\\`*_{}[]()#+-.!|>~<"
        .contains(c)
        .then(|| (i + 2, c.to_string()))
}

/// `re.sub(r"(?<!\w)[*_]|[*_](?!\w)", "", s)`: lookarounds read the input.
fn strip_emphasis(s: &[char]) -> String {
    let mut out = String::with_capacity(s.len());
    for (i, &c) in s.iter().enumerate() {
        if matches!(c, '*' | '_') {
            let before = i > 0 && is_word(s[i - 1]);
            let after = s.get(i + 1).is_some_and(|n| is_word(*n));
            if !before || !after {
                continue;
            }
        }
        out.push(c);
    }
    out
}

/// `doc_sync.normalise_line`: the comparison form; `""` means no content.
pub fn normalise_line(line: &str) -> String {
    let mut folded = String::with_capacity(line.len());
    line.trim_end_matches(['\r', '\n'])
        .chars()
        .for_each(|c| fold(c, &mut folded));
    let s = folded.replace('\t', " | ");
    let st = strip(&s);
    let text: String = if st.starts_with('|') {
        let cells: Vec<&str> = st.trim_matches('|').split('|').map(strip).collect();
        let all_sep = cells.iter().all(|c| c.is_empty() || sep_cell(c));
        if all_sep && cells.iter().any(|c| !c.is_empty()) {
            return String::new();
        }
        cells.join(" | ")
    } else {
        let mut chars: Vec<char> = s.chars().collect();
        let steps: [Strip; 3] = [strip_heading, strip_quote, strip_list];
        for step in steps {
            if let Some(end) = step(&chars) {
                chars.drain(..end);
            }
        }
        chars.into_iter().collect()
    };
    let chars: Vec<char> = text.chars().collect();
    let chars = sub(&chars, link_at);
    let chars = sub(&chars, autolink_at);
    let chars = sub(&chars, tag_at);
    let chars = sub(&chars, escape_at);
    let text: String = chars.into_iter().collect();
    let text = text
        .replace("**", "")
        .replace("__", "")
        .replace("~~", "")
        .replace('`', "");
    let chars: Vec<char> = text.chars().collect();
    let text = collapse_space(&strip_emphasis(&chars));
    let rule =
        text.chars().count() >= 3 && text.chars().all(|c| matches!(c, '-' | '*' | '_' | '='));
    if rule { String::new() } else { text }
}

/// One content line of a text: (comparison form, raw line, 1-based line number).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    /// [`normalise_line`] of the line.
    pub norm: String,
    /// The line as written.
    pub raw: String,
    /// Its 1-based number among `str.splitlines()`.
    pub lineno: usize,
}

/// `doc_sync.blocks`: each line with content; fence markers and blanks dropped.
pub fn blocks(text: &str) -> Vec<Block> {
    splitlines(text)
        .into_iter()
        .enumerate()
        .filter(|(_, raw)| !strip(raw).starts_with("```"))
        .filter_map(|(n, raw)| {
            let norm = normalise_line(raw);
            (!norm.is_empty()).then(|| Block {
                norm,
                raw: raw.to_owned(),
                lineno: n + 1,
            })
        })
        .collect()
}
