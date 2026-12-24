//! The assignments a command really makes: `NAME=value` words in command
//! position, outside quotes and comments (#13020).
//!
//! Why: [`super::Assigned`] decides whether a destination variable resolves by
//! the sources it is assigned from. Read from raw text, a `# d=$(mktemp)`
//! comment counted as a `mktemp`, and an assignment after the write counted
//! as the value the write used, which let a write through an inherited
//! variable pass as a `mktemp` path. #13020 ruling (b): this reading only adds
//! refusals; the raw-text reading still applies too, so an echoed `B=$B`
//! still counts.
//! What: [`assignments`] lexes the text into words and operators the way the
//! shell splits a simple command. A word counts when it is `NAME=value` or
//! `NAME+=value`, its first byte unquoted, and it sits in command position:
//! first in a simple command, after other assignments or a reserved word, or
//! an operand of `export`, `local`, `declare`, `typeset` or `readonly`. A
//! comment is skipped. A `$( )`, backtick or process-substitution body is
//! lexed in turn, its offsets kept relative to the whole text. An unclosed
//! quote or substitution ends the scan: what follows is not recorded, so a
//! write through it stays unresolved. [`first_references`] finds where each name is
//! first expanded, for the order test. #13020 fix round: `command`, `builtin`
//! and `time`, with their options, keep command position for the next word.
//! Test: `pm_guard_assigned_dest_tests.rs`
//! (`an_assignment_only_counts_in_command_position_13020`,
//! `an_assignment_after_the_write_does_not_resolve_it_13020`,
//! `an_echoed_assignment_still_refuses_13020`).

use std::collections::BTreeMap;

use crate::commands::pm_guard_bash::shell_lex::QuoteScan;

/// One assignment word in command position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Assignment<'a> {
    /// The variable name.
    pub(super) name: &'a str,
    /// `NAME+=value`.
    pub(super) append: bool,
    /// The value as written, quotes kept.
    pub(super) value: &'a str,
    /// The byte offset of the name in the lexed text.
    pub(super) at: usize,
}

/// Reserved words after which the next word is still in command position.
const KEYWORDS: [&str; 15] = [
    "!", "{", "}", "if", "then", "else", "elif", "fi", "do", "done", "while", "until", "time",
    "esac", "in",
];

/// Builtins whose operands are assignments.
const DECLARERS: [&str; 5] = ["export", "local", "declare", "typeset", "readonly"];

/// Every assignment `text` makes in command position, in text order, those
/// inside substitution bodies included.
pub(super) fn assignments(text: &str) -> Vec<Assignment<'_>> {
    let mut out = Vec::new();
    lex(text, 0, text.len(), &mut out, &mut Vec::new());
    out.sort_by_key(|a| a.at);
    out
}

/// Each `for NAME` head in command position, with the name's byte offset.
pub(super) fn loop_names(text: &str) -> Vec<(&str, usize)> {
    let mut loops = Vec::new();
    lex(text, 0, text.len(), &mut Vec::new(), &mut loops);
    loops
}

/// Lex `text[from..to]`, pushing each assignment onto `out` and each `for`
/// name onto `loops`.
fn lex<'a>(
    text: &'a str,
    from: usize,
    to: usize,
    out: &mut Vec<Assignment<'a>>,
    loops: &mut Vec<(&'a str, usize)>,
) {
    let bytes = text.as_bytes();
    let (mut i, mut command, mut declarer, mut target) = (from, true, false, false);
    // #13020 fix round: options of `time`, `command` and `builtin`.
    let mut prefix = false;
    let mut head = false;
    while i < to {
        match bytes[i] {
            b' ' | b'\t' => i += 1,
            b'\\' if bytes.get(i + 1) == Some(&b'\n') => i += 2,
            b'#' => {
                // A comment runs to the end of the line.
                i = text[i..to].find('\n').map_or(to, |n| i + n);
            }
            b';' | b'&' | b'|' | b'(' | b')' | b'\n' => {
                (command, declarer, target, prefix) = (true, false, false, false);
                head = false;
                i += 1;
            }
            _ => {
                let mut bodies = Vec::new();
                let Some(end) = word_end(text, i, to, &mut bodies) else {
                    return;
                };
                for (start, stop) in bodies {
                    lex(text, start, stop, out, loops);
                }
                let word = &text[i..end];
                let at = i;
                i = end;
                if std::mem::take(&mut target) {
                    continue;
                }
                if std::mem::take(&mut head) {
                    loops.push((word, at));
                    continue;
                }
                if let Some(rest) = redirect_rest(word) {
                    target = rest.is_empty();
                    continue;
                }
                if (command || declarer)
                    && let Some((name, append, value)) = split_assignment(word)
                {
                    out.push(Assignment {
                        name,
                        append,
                        value,
                        at,
                    });
                    continue;
                }
                if declarer {
                    continue;
                }
                if command && prefix && word.starts_with('-') {
                    continue;
                }
                if command && KEYWORDS.contains(&word) {
                    prefix = word == "time";
                    continue;
                }
                // #13020 fix round: these run the next word, `export` included.
                if command && matches!(word, "command" | "builtin") {
                    prefix = true;
                    continue;
                }
                head = command && word == "for";
                declarer = command && DECLARERS.contains(&word);
                command = false;
            }
        }
    }
}

/// The end of the word starting at `i`, recording each substitution body's
/// span in `bodies`; `None` when a quote or substitution does not close.
fn word_end(
    text: &str,
    mut i: usize,
    to: usize,
    bodies: &mut Vec<(usize, usize)>,
) -> Option<usize> {
    let bytes = text.as_bytes();
    while i < to {
        match bytes[i] {
            b' ' | b'\t' | b'\n' | b';' | b'&' | b'|' | b')' => return Some(i),
            b'(' if i == 0 || !matches!(bytes[i - 1], b'$' | b'<' | b'>' | b'=') => {
                return Some(i);
            }
            b'\\' => i += 2,
            // `$'…'` takes `\'` as a quote, not a close.
            b'$' if bytes.get(i + 1) == Some(&b'\'') => i = ansi_c_end(text, i + 2, to)?,
            b'\'' => i += text[i + 1..to].find('\'')? + 2,
            b'"' => i = double_quoted_end(text, i + 1, to, bodies)?,
            b'`' => i = backtick_end(text, i + 1, to, bodies)?,
            b'$' | b'<' | b'>' if bytes.get(i + 1) == Some(&b'(') => {
                let close = paren_end(text, i + 2, to)?;
                bodies.push((i + 2, close));
                i = close + 1;
            }
            b'$' if bytes.get(i + 1) == Some(&b'{') => i = brace_end(text, i + 2, to)?,
            _ => i += 1,
        }
    }
    Some(to.min(i))
}

/// The offset after the `"` closing a double-quoted string opened before `i`.
fn double_quoted_end(
    text: &str,
    mut i: usize,
    to: usize,
    bodies: &mut Vec<(usize, usize)>,
) -> Option<usize> {
    let bytes = text.as_bytes();
    while i < to {
        match bytes[i] {
            b'"' => return Some(i + 1),
            b'\\' => i += 2,
            b'`' => i = backtick_end(text, i + 1, to, bodies)?,
            b'$' if bytes.get(i + 1) == Some(&b'(') => {
                let close = paren_end(text, i + 2, to)?;
                bodies.push((i + 2, close));
                i = close + 1;
            }
            b'$' if bytes.get(i + 1) == Some(&b'{') => i = brace_end(text, i + 2, to)?,
            _ => i += 1,
        }
    }
    None
}

/// The offset after the backtick closing one opened before `i`.
fn backtick_end(
    text: &str,
    mut i: usize,
    to: usize,
    bodies: &mut Vec<(usize, usize)>,
) -> Option<usize> {
    let start = i;
    let bytes = text.as_bytes();
    while i < to {
        match bytes[i] {
            b'\\' => i += 2,
            b'`' => {
                bodies.push((start, i));
                return Some(i + 1);
            }
            _ => i += 1,
        }
    }
    None
}

/// The offset of the `)` closing a `(` opened before `i`, quotes respected.
fn paren_end(text: &str, mut i: usize, to: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut depth = 1usize;
    let mut ignored = Vec::new();
    while i < to {
        match bytes[i] {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            b'\\' => i += 1,
            b'$' if bytes.get(i + 1) == Some(&b'\'') => i = ansi_c_end(text, i + 2, to)? - 1,
            b'\'' => i += text[i + 1..to].find('\'')? + 1,
            b'"' => i = double_quoted_end(text, i + 1, to, &mut ignored)? - 1,
            b'`' => i = backtick_end(text, i + 1, to, &mut ignored)? - 1,
            _ => {}
        }
        i += 1;
    }
    None
}

/// The offset after the `'` closing a `$'` string opened before `i`.
fn ansi_c_end(text: &str, mut i: usize, to: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    while i < to {
        match bytes[i] {
            b'\\' => i += 2,
            b'\'' => return Some(i + 1),
            _ => i += 1,
        }
    }
    None
}

/// The offset after the `}` closing a `${` opened before `i`.
fn brace_end(text: &str, mut i: usize, to: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut depth = 1usize;
    let mut ignored = Vec::new();
    while i < to {
        match bytes[i] {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i + 1);
                }
            }
            b'\\' => i += 1,
            b'\'' => i += text[i + 1..to].find('\'')? + 1,
            b'"' => i = double_quoted_end(text, i + 1, to, &mut ignored)? - 1,
            _ => {}
        }
        i += 1;
    }
    None
}

/// For a redirection word (`>`, `2>>`, `<<'EOF'`, `&>out`), what follows the
/// operator; `None` for any other word.
fn redirect_rest(word: &str) -> Option<&str> {
    let rest = word.trim_start_matches(|c: char| c.is_ascii_digit());
    let rest = rest
        .strip_prefix('&')
        .filter(|r| r.starts_with('>'))
        .unwrap_or(rest);
    if !rest.starts_with(['<', '>']) {
        return None;
    }
    Some(rest.trim_start_matches(['<', '>', '&', '|', '-']))
}

/// `word` as `(name, append, value)` when it is an assignment whose name is
/// unquoted.
fn split_assignment(word: &str) -> Option<(&str, bool, &str)> {
    let (left, value) = word.split_once('=')?;
    let (name, append) = match left.strip_suffix('+') {
        Some(name) => (name, true),
        None => (left, false),
    };
    super::is_shell_name(name).then_some((name, append, value))
}

/// The offset where `text` first expands each name `found` assigns (`$name`
/// or `${name…}`, a longer name excluded).
///
/// #13020 fix round 2: only a real expansion counts. A `$` inside single
/// quotes, after a `\`, or in a comment expands nothing, so an awk pattern
/// naming `$RD` is not a use of `RD`.
/// Test: `a_name_in_single_quotes_is_not_a_use_13020`.
pub(super) fn first_references<'a>(
    text: &'a str,
    found: &[Assignment<'_>],
) -> BTreeMap<&'a str, usize> {
    let mut first = BTreeMap::new();
    if found.is_empty() {
        return first;
    }
    for at in live_dollars(text) {
        let after = &text[at + 1..];
        let after = after.strip_prefix('{').unwrap_or(after);
        let end = after
            .find(|c: char| c != '_' && !c.is_ascii_alphanumeric())
            .unwrap_or(after.len());
        if end > 0 {
            first.entry(&after[..end]).or_insert(at);
        }
    }
    first
}

/// The offsets of each `$` in `text` the shell expands: not inside single
/// quotes, not escaped by a `\`, and not in a comment.
fn live_dollars(text: &str) -> Vec<usize> {
    let scan = QuoteScan::new(text);
    let bytes = text.as_bytes();
    let mut live = Vec::new();
    let mut comment = false;
    // The `\` run that ends just before this byte.
    let mut slashes = 0usize;
    for (i, &c) in bytes.iter().enumerate() {
        if c == b'\n' {
            comment = false;
        }
        let escaped = slashes % 2 == 1;
        slashes = if c == b'\\' { slashes + 1 } else { 0 };
        let starts_word = i == 0
            || matches!(
                bytes[i - 1],
                b' ' | b'\t' | b'\n' | b';' | b'&' | b'|' | b'(' | b')'
            );
        if c == b'#' && scan.is_unquoted(i) && starts_word {
            comment = true;
        }
        if c == b'$' && !comment && !escaped && scan.allows_substitution(i) {
            live.push(i);
        }
    }
    live
}
