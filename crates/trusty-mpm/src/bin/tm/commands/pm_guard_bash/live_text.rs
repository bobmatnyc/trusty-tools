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

use super::super::super::qualifier;
use crate::commands::pm_guard_bash::heredoc::{DataBody, HeredocBodies, blank_spans};
use crate::commands::pm_guard_bash::heredoc_cut::cut_heredocs;
use crate::commands::pm_guard_bash::heredoc_line::line_runs_a_shell;
use crate::commands::pm_guard_bash::shell_lex::QuoteScan;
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
    let Some(texts) = read_texts(command) else {
        return qualifier::runs_qualifier_code(command);
    };
    texts.iter().any(|text| match live_text(text) {
        Some(live) => qualifier::holds_qualifier_code(&live),
        None => qualifier::runs_qualifier_code(text),
    })
}

/// Every text of `command` a shell runs, as the write readers find them;
/// `None` when one cannot be read.
///
/// What: a here-document its own command does not hand to a shell is cut
/// first ([`body_is_run`], [`cut_heredocs`]); the substitutions an unquoted
/// one expands are read as texts, and so is the body a function or alias the
/// command defines may hand to a shell.
/// Test: `a_quoted_list_beside_a_closed_heredoc_is_data_13972`,
/// `a_heredoc_a_defined_function_reads_is_judged_13972`.
fn read_texts(command: &str) -> Option<Vec<String>> {
    let heredocs = HeredocBodies::scan(command);
    if heredocs.bodies().is_empty() {
        return write_texts(command);
    }
    let live = live_text(command)?;
    let run = |body: &&DataBody| body_is_run(command, &live, body);
    let data: Vec<&DataBody> = heredocs.bodies().iter().filter(|b| !run(b)).collect();
    let mut texts = write_texts(&cut_heredocs(command, data))?;
    // The write readers lift a named shell's body, and not a function's.
    let defined = heredocs.data().iter().filter(run);
    texts.extend(defined.map(|b| command[b.span.0..b.span.1].to_owned()));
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
    if words().any(|word| is_defined(command, word.trim_start_matches(['(', '{']))) {
        return true;
    }
    let head = &live[..start + cut];
    let placed = QuoteScan::nested(head).balanced
        && head.matches('(').count() == head.matches(')').count()
        && !words().any(|word| matches!(word, "}" | "done" | "fi" | "esac"));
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

/// Whether `command` defines `word` itself, not a longer name that holds it,
/// as a function or an alias.
fn is_defined(command: &str, word: &str) -> bool {
    let in_name = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '.');
    let name = word
        .chars()
        .next()
        .is_some_and(|c| c == '_' || c.is_ascii_alphabetic());
    name && command.match_indices(word).any(|(at, _)| {
        let (before, after) = (&command[..at], &command[at + word.len()..]);
        !before.ends_with(in_name)
            && (after.starts_with("()")
                || after.starts_with(" ()")
                || (before.ends_with("function ") && !after.starts_with(in_name))
                || (before.ends_with("alias ") && after.starts_with('=')))
    })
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
