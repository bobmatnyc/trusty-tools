//! Which text of a command is live shell text for the #13972 rule, and
//! whether a zsh glob qualifier sits in it.
//!
//! Why: the #13941 check ([`qualifier::runs_qualifier_code`]) reads quoted and
//! unquoted text alike, so a `jq` filter, a regex or a here-document of Python
//! counted as code that may change directory, and the relative write after it
//! was refused (Architect ruling D-13972i, option a).
//! What: [`runs_live_qualifier`] reads each text the write readers judge as a
//! command (`sh -c` and `eval` strings, substitutions, here-documents a shell
//! runs) and counts only a list whose `(` is unquoted there. Quoted text
//! INSIDE such a list still counts: zsh 5.9 runs `*("e:…:")`. A text the quote
//! map cannot read keeps the #13941 reading, so it fails closed. The #13941
//! rule itself (`finish_unmodeled`) does not use this file.
//! Test: `quoted_qualifier_text_is_not_unseen_code_13972`,
//! `an_unquoted_qualifier_before_a_protected_write_is_refused_13972`,
//! `a_qualifier_in_text_a_shell_runs_is_unseen_code_13972`.

use std::collections::HashSet;

use super::super::super::qualifier;
use crate::commands::pm_guard_bash::heredoc::{DataBody, HeredocBodies, blank_spans};
use crate::commands::pm_guard_bash::heredoc_cut::cut_heredocs;
use crate::commands::pm_guard_bash::heredoc_line::line_runs_a_shell;
use crate::commands::pm_guard_bash::shell_lex::{Nest, QuoteScan};
use crate::commands::pm_guard_bash::substitutions::{
    blank_shell_comments, expanding_heredoc_substitutions,
};
use crate::commands::pm_guard_bash::write_targets::write_texts;
use crate::commands::pm_guard_work_budget::spend;

/// The control characters [`live_text`] hides where the shell reads them as
/// text.
const OPERATORS: [char; 5] = ['(', ')', ';', '&', '|'];

/// Whether `command`, or a text in it that the guard reads as a command,
/// holds glob-qualifier code in a list with an unquoted `(` (#13972).
/// Test: see the module doc.
pub(super) fn runs_live_qualifier(command: &str) -> bool {
    if !command.contains('(') {
        return false;
    }
    let texts = read_texts(command);
    let holds = match &texts {
        Some(texts) => texts.iter().any(|text| holds_live_qualifier(text)),
        None => qualifier::runs_qualifier_code(command),
    };
    holds || a_function_body_holds_qualifier(command, texts.unwrap_or_default())
}

/// Whether one text holds qualifier code: read live, else quote-blind.
fn holds_live_qualifier(text: &str) -> bool {
    match live_text(text) {
        Some(live) => qualifier::holds_qualifier_code(&live),
        None => qualifier::runs_qualifier_code(text),
    }
}

/// Whether a here-document body that a function or alias defined in
/// `command` reads holds qualifier code; `texts` are the texts of `command`.
///
/// Why: such a function may hand the body to a shell, and the write readers
/// lift only a body whose operator line names a shell.
/// What: each body [`function_bodies`] finds in `command`, in `texts` and in
/// the bodies themselves is read as the body of `zsh <<E` is
/// ([`write_texts`]). A body that reader gives up on is read quote-blind.
/// Test: `a_heredoc_a_defined_function_reads_is_judged_13972`.
fn a_function_body_holds_qualifier(command: &str, texts: Vec<String>) -> bool {
    let mut queue = texts;
    queue.push(command.to_owned());
    let mut judged = HashSet::new();
    while let Some(text) = queue.pop() {
        for body in function_bodies(command, &text) {
            // Each body is judged once, so the walk ends.
            if !judged.insert(body.to_owned()) {
                continue;
            }
            let Some(inner) = write_texts(body) else {
                if qualifier::holds_qualifier_code(body) {
                    return true;
                }
                queue.push(body.to_owned());
                continue;
            };
            if inner.iter().any(|text| holds_live_qualifier(text)) {
                return true;
            }
            queue.extend(inner);
        }
    }
    false
}

/// Each here-document body of `text` whose reader is a function or alias
/// that `text` or the whole `command` defines.
///
/// What: a body counts when a word of [`reader_part`] is defined; when the
/// quotes of `text` cannot be read, a word of the whole operator line.
fn function_bodies<'a>(command: &str, text: &'a str) -> Vec<&'a str> {
    let heredocs = HeredocBodies::scan(text);
    if heredocs.bodies().is_empty() {
        return Vec::new();
    }
    let live = live_text(text);
    let mut names = defined_names(command);
    names.extend(defined_names(text));
    let read_by_function = |body: &&DataBody| {
        let part = match &live {
            Some(live) => reader_part(live, body.operator_line),
            None => &text[body.operator_line.0..body.operator_line.1],
        };
        part.split(|c: char| !in_name(c))
            .any(|word| names.contains(word))
    };
    let bodies = heredocs.bodies().iter().filter(read_by_function);
    bodies.map(|b| &text[b.span.0..b.span.1]).collect()
}

/// The part of `live` that can name the program reading the here-document
/// opened on the operator line `(start, end)`.
///
/// What: from the last separator before the `<<` to the line's end, in the
/// statement that holds the line, which starts earlier when a quote or a
/// substitution runs over lines. The whole statement when that separator sits
/// in an open quote, substitution or `(`, or when the line opens several
/// here-documents; all text up to the line's end when a compound command
/// (`done`, `}`) reads the body. A `NAME()` that opens a definition before
/// the `<<` names no reader.
fn reader_part(live: &str, (start, end): (usize, usize)) -> &str {
    let (mut nest, mut at, mut from) = (Nest::default(), 0, 0);
    for line in live[..start].split_inclusive('\n') {
        at += line.len();
        nest = QuoteScan::nested_from(line, nest).1;
        if nest == Nest::default() && !line.ends_with("\\\n") {
            from = at;
        }
    }
    let statement = &live[from..end];
    let line = &live[start..end];
    let Some(op) = line.find("<<") else {
        return statement;
    };
    let before = &live[from..start + op];
    let cut = after_last_separator(before);
    if before[cut..].split_whitespace().any(ends_a_compound) {
        return &live[..end];
    }
    if line.matches("<<").count() > 1 || !is_closed(&before[..cut]) {
        return statement;
    }
    let define = before[cut..]
        .rfind("()")
        .filter(|&at| before[cut..cut + at].trim_end().ends_with(in_name));
    &statement[cut + define.map_or(0, |at| at + 2)..]
}

/// Whether `head` leaves no quote, substitution or `(` open.
fn is_closed(head: &str) -> bool {
    QuoteScan::nested(head).balanced && head.matches('(').count() == head.matches(')').count()
}

/// Whether `word` ends a compound command.
fn ends_a_compound(word: &str) -> bool {
    matches!(word, "}" | "done" | "fi" | "esac")
}

/// Every text of `command` a shell runs, as the write readers find them;
/// `None` when one cannot be read.
///
/// What: a here-document its own command does not hand to a shell is cut
/// first ([`body_is_run`], [`cut_heredocs`]); the substitutions an unquoted
/// one expands are read as texts.
/// Test: `a_quoted_list_beside_a_closed_heredoc_is_data_13972`.
fn read_texts(command: &str) -> Option<Vec<String>> {
    let heredocs = HeredocBodies::scan(command);
    if heredocs.bodies().is_empty() {
        return write_texts(command);
    }
    let live = live_text(command)?;
    let run = |body: &&DataBody| body_is_run(command, &live, body);
    let data: Vec<&DataBody> = heredocs.bodies().iter().filter(|b| !run(b)).collect();
    let mut texts = write_texts(&cut_heredocs(command, data))?;
    for substitution in expanding_heredoc_substitutions(command, &heredocs) {
        texts.extend(write_texts(substitution.text())?);
    }
    Some(texts)
}

/// `text` with here-documents and comments blanked, and each of
/// [`OPERATORS`] that is quoted or escaped read as `\u{1}`; every byte keeps
/// its offset. `None` when the quote map cannot be trusted: open quotes, a
/// here-document the scan gave up on, or `\'` beside a `$'…'` string.
/// Test: `live_text_hides_quoted_operators_only_13972`.
pub(super) fn live_text(text: &str) -> Option<String> {
    spend(text.len());
    let heredocs = HeredocBodies::scan(text);
    if heredocs.lost_confidence() || heredocs.is_unscannable() {
        return None;
    }
    let bodies: Vec<(usize, usize)> = heredocs.bodies().iter().map(|b| framed(text, b)).collect();
    let shown = blank_shell_comments(&blank_spans(text, &bodies));
    let quotes = QuoteScan::nested(&shown);
    let ansi = shown.contains("$'") && shown.contains("\\'");
    if !quotes.balanced || ansi || shown.len() != text.len() {
        return None;
    }
    let mut out = String::with_capacity(shown.len());
    // Whether the byte before is an unescaped `\`, or an unescaped `$`.
    let (mut escaped, mut dollar) = (false, false);
    for (at, c) in shown.char_indices() {
        // `"$(` opens a substitution, though its `(` sits in the quotes.
        let hidden = (escaped || !quotes.is_unquoted(at)) && !(c == '(' && dollar);
        out.push(if hidden && OPERATORS.contains(&c) {
            '\u{1}'
        } else {
            c
        });
        let expands = !escaped && quotes.allows_substitution(at);
        (escaped, dollar) = (expands && c == '\\', expands && c == '$');
    }
    Some(out)
}

/// The span of `body` and its terminator line.
fn framed(command: &str, body: &DataBody) -> (usize, usize) {
    let (start, end) = body.span;
    let line = command[end..].find('\n').map_or(command.len(), |n| end + n);
    (start, line)
}

/// Whether a shell may read here-document `body` of `command`; `live` is
/// [`live_text`] of `command`.
///
/// Why: `bash x.sh "$(date)"; python3 - <<'E'` names a shell on the operator
/// line, but Python reads the body.
/// What: [`line_runs_a_shell`] on the operator line from its last separator
/// before the `<<` on; on the whole line when a quote, a substitution or a
/// `(` is open at that separator, or a compound command (`done`, `}`) ends
/// there. A program the command defines as a function or alias runs it.
/// Test: `a_heredoc_body_belongs_to_its_own_command_13972`.
fn body_is_run(command: &str, live: &str, body: &DataBody) -> bool {
    let (start, end) = body.operator_line;
    let (line, shown) = (&command[start..end], &live[start..end]);
    let Some(op) = shown.find("<<") else {
        return true;
    };
    let cut = after_last_separator(&shown[..op]);
    let owner = &line[cut..op];
    let words = || owner.split_whitespace();
    let names = defined_names(command);
    if words().any(|word| names.contains(word.trim_start_matches(['(', '{']))) {
        return true;
    }
    let head = &live[..start + cut];
    let placed = is_closed(head) && !words().any(ends_a_compound);
    line_runs_a_shell(if placed { &line[cut..] } else { line })
}

/// The byte past the last `;`, `&` or `|` of `shown` that is no part of a
/// redirect (`2>&1`, `&>`, `>|`); 0 when there is none.
fn after_last_separator(shown: &str) -> usize {
    let bytes = shown.as_bytes();
    let separates = |at: &usize| {
        let redirect = at
            .checked_sub(1)
            .is_some_and(|before| matches!(bytes[before], b'<' | b'>'))
            || (bytes[*at] == b'&' && bytes.get(at + 1) == Some(&b'>'));
        matches!(bytes[*at], b';' | b'&' | b'|') && !redirect
    };
    (0..bytes.len())
        .rev()
        .find(separates)
        .map_or(0, |at| at + 1)
}

/// Whether `c` may stand in a function's name.
fn in_name(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '-' | '.')
}

/// The names `text` defines as a function (`NAME()`, `function NAME`) or an
/// alias (`alias NAME=`), whole names only.
fn defined_names(text: &str) -> HashSet<&str> {
    let blank = [' ', '\t'];
    let first = |rest: &str| rest.find(|c: char| !in_name(c)).unwrap_or(rest.len());
    let mut names = HashSet::new();
    for (at, _) in text.match_indices('(') {
        if text[at + 1..].trim_start_matches(blank).starts_with(')') {
            let before = text[..at].trim_end_matches(blank);
            names.insert(&before[before.trim_end_matches(in_name).len()..]);
        }
    }
    for (at, word) in text.match_indices("function") {
        let after = &text[at + word.len()..];
        let rest = after.trim_start_matches(blank);
        if rest.len() < after.len() {
            names.insert(&rest[..first(rest)]);
        }
    }
    for (at, word) in text.match_indices("alias ") {
        let rest = &text[at + word.len()..];
        let end = first(rest);
        if rest[end..].starts_with('=') {
            names.insert(&rest[..end]);
        }
    }
    names.retain(|name| name.starts_with(|c: char| c == '_' || c.is_ascii_alphabetic()));
    names
}

/// `line`'s `words`, each reading `\u{1}` for the [`OPERATORS`] the shell
/// reads as text, from `live`, the [`live_text`] of the whole `text` that
/// holds `line` (#13972). `None` when the words cannot be placed in it.
///
/// Why: a quoted message runs over many lines. Read alone, its line
/// `it works (see above).` looks like an unquoted `)` before a `.`.
/// Test: `a_quoted_message_line_sources_no_file_13972`.
pub(super) fn marks_in(
    live: &str,
    text: &str,
    line: &str,
    words: &[String],
) -> Option<Vec<String>> {
    let start = (line.as_ptr() as usize).checked_sub(text.as_ptr() as usize)?;
    let shown = live.get(start..start + line.len())?;
    // No live operator on the line: each one its words hold is text.
    if !shown.contains([')', ';', '&', '|']) {
        return Some(vec!["\u{1}".to_owned(); words.len()]);
    }
    let marks: Vec<String> = shown.split_whitespace().map(str::to_owned).collect();
    let as_written = line.split_whitespace().eq(words.iter().map(String::as_str));
    (as_written && marks.len() == words.len()).then_some(marks)
}

#[cfg(test)]
mod tests {
    use super::{live_text, read_texts};

    /// #13972: a quoted or escaped operator is hidden; a live one, a `"$(`
    /// and an operator inside that substitution stay.
    #[test]
    fn live_text_hides_quoted_operators_only_13972() {
        for (text, live) in [
            ("print *(e:'a)b':)", "print *(e:'a\u{1}b':)"),
            ("jq '.x(1);' f; ls", "jq '.x\u{1}1\u{1}\u{1}' f; ls"),
            ("find \\( -name x \\)", "find \\\u{1} -name x \\\u{1}"),
            ("echo \"(a) $(b; c)\"", "echo \"\u{1}a\u{1} $(b; c)\""),
            ("ls # don't (x\nls (a)", "ls           \nls (a)"),
        ] {
            assert_eq!(live_text(text).as_deref(), Some(live), "{text:?}");
        }
        for text in ["echo 'a", "print $'a\\'b'"] {
            assert_eq!(live_text(text), None, "{text:?}");
        }
    }

    /// #13972: a body goes to the command that owns its `<<`; the shell
    /// earlier on the line does not read it. A shell, a function and a
    /// compound command keep theirs.
    #[test]
    fn a_heredoc_body_belongs_to_its_own_command_13972() {
        let body = "x(e:1)";
        let read = |line: &str| {
            let command = format!("{line} <<'E'\n{body}\nE");
            read_texts(&command).is_none_or(|texts| texts.iter().any(|text| text.contains(body)))
        };
        for line in [
            "cat",
            "bash x.sh \"$(date)\" 2>&1; python3 -",
            "f() { ls; }; bash x.sh; python3 -",
        ] {
            assert!(!read(line), "{line:?}");
        }
        for line in [
            "bash",
            "true; bash 2>&1",
            "f() { bash; }; f",
            "bash -c ls; { ls; }",
            "ls \"$(bash -s",
        ] {
            assert!(read(line), "{line:?}");
        }
    }
}
