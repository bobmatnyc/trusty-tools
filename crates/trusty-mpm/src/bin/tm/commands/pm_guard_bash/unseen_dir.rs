//! Whether code the guard does not read may move the directory a relative
//! write starts in (#13972).
//!
//! Why: a sourced file, zsh glob-qualifier code, an `eval`, or a trap or
//! alias body can change directory before a relative write, so the write was
//! judged in a directory the shell may have left (`. ./x.sh; tee config.toml`).
//! What: [`unseen_order`] finds such code; the command then gets an `Unseen`
//! mark, after which the trust-anchor rule refuses every write that starts in
//! the working directory (AC1). A sourced file is always unseen code,
//! whatever its operand or content: the shell runs the source command's own
//! substitutions before it reads the file, so no reading of the file by the
//! guard holds (Architect ruling D-13972h1, option b). Architect ruling 12-22
//! 04:00Z (AC6): a trap or alias body is unseen code unless
//! [`handler_body_is_clear`] accepts it: every command in it is on an
//! allowlist ([`Grammar`]). A wrapper directory the guard reads in full
//! (`env -C DIR`) keeps the #12419 placement for its own program's writes
//! only (#13972 fix round). Ruling D-13972i (option a): a glob qualifier
//! counts only where the shell reads it as code (`live_text.rs`), and
//! resetting a trap (`trap - NAME`) is no unseen code.
//! Test: `pm_guard_trust_anchor_unseen_dir_tests.rs`.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;

use super::super::{Assigned, is_shell_name, line_words};
use super::Unmodeled;
use crate::commands::pm_guard_bash::heredoc::HeredocBodies;
use crate::commands::pm_guard_bash::heredoc::scan_work::{Site, charge};
use crate::commands::pm_guard_bash::shell_lex::{QuoteScan, WrappedCommand, wrapped_command};
use crate::commands::pm_guard_bash::write_targets::blank_data_bodies;
use crate::commands::pm_guard_bash::{
    MAX_SUBSTITUTION_DEPTH, split_heredoc_bodies, split_shell_segments_raw, tokenize,
};

// #13972: the text the shell reads as code.
#[path = "live_text.rs"]
mod live;
use live::runs_live_qualifier;

/// Whether `command` runs code the guard does not read, and if so whether the
/// command's order can be trusted; `None` when it runs none.
///
/// What: `Some` when `command`, wrapped strings included, holds a `.`,
/// `source` or `eval` in command position, a trap or alias body that
/// [`handler_body_is_clear`] refuses, or a live glob qualifier
/// ([`runs_live_qualifier`]). `Some(false)` when
/// the unseen code may run before a write written ahead of it: in a loop, a
/// `repeat` or a function body, or as glob-qualifier code (#13972, Architect
/// ruling 12-22 04:19Z).
/// Test: `relative_writes_after_unseen_code_are_refused_13972`,
/// `a_substitution_on_the_source_command_keeps_it_unseen_13972`,
/// `a_cd_in_a_trap_or_alias_body_refuses_relative_writes_13972`,
/// `a_write_before_unseen_code_keeps_its_verdict_13972`,
/// `a_write_before_unseen_code_in_a_loop_is_refused_13972`.
pub(crate) fn unseen_order(command: &str) -> Option<bool> {
    if runs_live_qualifier(command) {
        return Some(false);
    }
    unseen_text_order(command)
}

/// The unseen code of the segments one walk judges, a glob qualifier
/// excepted, which [`unseen_order`] reads from the whole command (#13972).
///
/// Why: the walk judges a wrapper's segment and then the text inside it, so a
/// full read of each segment read the innermost text once per level; a short
/// command of nested wrappers took several times the guard's usual time.
/// What: [`Self::first_in`] answers for the segments in walk order. The
/// caller uses only the first segment that runs unseen code, so nothing is
/// read after it. Until then each text read to its end with nothing found is
/// kept, and is not read again.
/// Test: `a_nested_command_is_read_once_per_level_13972`,
/// `a_segment_answer_matches_the_full_read_13972`.
#[derive(Default)]
pub(crate) struct UnseenReads {
    /// A segment of this walk runs unseen code.
    found: Cell<bool>,
    /// The texts that run none, themselves and in every wrapped string.
    clear: RefCell<HashSet<String>>,
}

impl UnseenReads {
    /// Whether `segment` is the first of the walk to run unseen code.
    pub(crate) fn first_in(&self, segment: &str) -> bool {
        if self.found.get() {
            return false;
        }
        // The framing of [`unseen_text_order`].
        let text = blank_data_bodies(segment, &HeredocBodies::scan(segment));
        let found = may_hold_unseen(&text) && self.runs_in(&text, 0);
        self.found.set(found);
        found
    }

    /// Whether `text`, `depth` wrappers deep, runs unseen code: the reading
    /// [`Assigned::scan`] gives [`Unmodeled`], stopped at the first find.
    ///
    /// What: text nested past [`MAX_SUBSTITUTION_DEPTH`] counts as unseen
    /// code; the walk refuses that nesting itself.
    fn runs_in(&self, text: &str, depth: usize) -> bool {
        if depth > MAX_SUBSTITUTION_DEPTH {
            return true;
        }
        if self.clear.borrow().contains(text) {
            return false;
        }
        charge(Site::TextRead, text.len());
        let (shown, _) = split_heredoc_bodies(text);
        let live = live_lines(&shown);
        let mut notes = Unmodeled::default();
        for line in shown.lines() {
            let words = line_words(line);
            let marks = marks_of(live.as_deref(), &shown, line, &words);
            notes.note(&words, marks.as_deref());
            if runs_unseen(&notes) {
                return true;
            }
        }
        for segment in split_shell_segments_raw(&shown) {
            if let WrappedCommand::Inner(inner) = wrapped_command(segment.trim())
                && self.runs_in(&inner, depth + 1)
            {
                return true;
            }
        }
        self.clear.borrow_mut().insert(text.to_owned());
        false
    }
}

/// Whether `notes` hold unseen code. AC6 counts an `eval` (#13972).
fn runs_unseen(notes: &Unmodeled) -> bool {
    notes.handler_unseen || notes.eval || notes.source_runs
}

/// [`unseen_order`] without the glob-qualifier reading.
fn unseen_text_order(command: &str) -> Option<bool> {
    // #13972 fix round 2: the body framing the write readers use, so a
    // `cat` body after `$D …` on its operator line is data here too.
    let text = blank_data_bodies(command, &HeredocBodies::scan(command));
    if !may_hold_unseen(&text) {
        return None;
    }
    let mut assigned = Assigned::default();
    assigned.scan(&text, 0);
    let notes = &assigned.unmodeled;
    runs_unseen(notes).then_some(!notes.in_loop)
}

/// Whether every name `command` assigns keeps the values the guard reads past
/// its unseen code (#13972 fix round 2).
///
/// Why: `eval 'F=$(mktemp); echo x > "$F"'` was refused as a write that
/// starts in the working directory, though `$F` is a temp path the guard
/// reads (#12322).
/// What: `true` only when the unseen code is `eval`s alone, each of one
/// single-quoted string ([`single_quoted_evals`]), which the assignment
/// reader reads in full. A sourced file, a trap or alias body the guard does
/// not clear, and glob-qualifier code each give `false`.
/// Test: `a_resolved_variable_after_a_read_eval_is_judged_by_its_values_13972`.
pub(crate) fn names_read_past(command: &str) -> bool {
    if runs_live_qualifier(command) || !single_quoted_evals(command) {
        return false;
    }
    let mut assigned = Assigned::default();
    assigned.scan(
        &blank_data_bodies(command, &HeredocBodies::scan(command)),
        0,
    );
    let notes = &assigned.unmodeled;
    !notes.handler_unseen && !notes.sourced
}

/// Whether each `eval` in `command`'s raw text takes one single-quoted
/// string and nothing more: `eval '…'` then a blank, `;`, `&`, `|`, `)` or
/// the end. Any other spelling (`eval "$X"`, `eval 'a'"$b"`, `eval 'a' b`)
/// gives `false`, as does any word that only contains `eval`.
fn single_quoted_evals(command: &str) -> bool {
    command.match_indices("eval").all(|(at, _)| {
        let rest = command[at + 4..].trim_start_matches([' ', '\t']);
        let Some(body) = rest.strip_prefix('\'') else {
            return false;
        };
        let Some(close) = body.find('\'') else {
            return false;
        };
        let after = body[close + 1..].trim_start_matches([' ', '\t']);
        after.chars().next().is_none_or(|c| ";&|)\n".contains(c))
    })
}

/// Whether `command`'s text, quotes and backslashes dropped, could hold a
/// source word, a trap or an alias: a cheap test before the full read.
fn may_hold_unseen(command: &str) -> bool {
    let (text, _) = split_heredoc_bodies(command);
    let text: String = text
        .chars()
        .filter(|c| !matches!(c, '\'' | '"' | '\\'))
        .collect();
    let word_end = |c: char| !(c.is_alphanumeric() || matches!(c, '/' | '.' | '_' | '-'));
    ["source", "trap", "alias", "eval"]
        .iter()
        .any(|word| text.contains(word))
        || text
            .match_indices('.')
            .any(|(at, _)| text[at + 1..].chars().next().is_none_or(word_end))
}

/// Whether a trap or alias `body` leaves the shell's directory as it was.
///
/// What: `false` for qualifier text; for a backslash or a here-document
/// anywhere; for a line whose quotes do not close or that the lexer cannot
/// read; and for a body [`Grammar`] does not accept. Reading too much only
/// keeps the mark.
/// #13972 fix round: the lexer drops a backslash, so `c\d` could be `cd`;
/// any backslash fails closed.
/// Test: `an_echo_or_colon_handler_keeps_a_relative_write_allowed_13972`,
/// `a_cd_after_an_echo_in_a_handler_refuses_a_relative_write_13972`,
/// `a_handler_body_holds_only_allowlisted_commands_13972`.
pub(super) fn handler_body_is_clear(body: &str) -> bool {
    if runs_live_qualifier(body) || body.contains('\\') || body.contains("<<") {
        return false;
    }
    let mut grammar = Grammar::default();
    body.lines().all(|line| grammar.line(line)) && grammar.done()
}

/// #13972 ruling 04:19Z: commands that take [`plain_text`] words here; none
/// changes directory.
const HANDLER_WORDS: [&str; 3] = ["echo", "printf", ":"];

/// The commands a declaration word may start: each takes only `NAME` and
/// `NAME=value` words here.
const DECLARATION_WORDS: [&str; 4] = ["export", "readonly", "typeset", "declare"];

/// Where [`Grammar`] stands.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum State {
    /// A command starts here.
    #[default]
    Start,
    /// Past an assignment: more assignments or the command's end.
    Assign,
    /// Past a [`DECLARATION_WORDS`] word: `NAME`, `NAME=value` or the command's end.
    Declare,
    /// Past `esac`: the command's end.
    End,
    /// After `case`: its subject word comes next.
    Subject,
    /// After the subject: `in` comes next.
    In,
    /// An arm's pattern, ending in an unquoted `)`, or `esac`.
    Pattern,
    /// Past a [`HANDLER_WORDS`] word: plain words or the command's end.
    Args,
}

/// The allowlist a trap or alias body is read against.
///
/// Why: #13972 second round (Architect ruling 19:56Z): a denylist of command
/// words left the arguments of any other command unread, so `repeat 1 $a$b
/// /` and `emulate zsh -c "$a$b /"` moved `zsh -f` to `/`.
/// What: every simple command is a plain assignment (`NAME=value`), a
/// [`DECLARATION_WORDS`] word followed only by `NAME` and `NAME=value` words,
/// or a [`HANDLER_WORDS`] word followed by plain words, and a value holds no expansion but `$NAME` and `${NAME}` ([`plain_text`]).
/// `case WORD in`, `PAT)`, `;;` and `esac` hold such commands, nested
/// included. Commands end at `;`, `;;` or a line end. Anything else fails:
/// another command word, `;&`, `;;&`, `|`, `&&`, a quoted `case`, `in` or
/// `esac`, and a body that ends inside a `case`. Comments and blank lines
/// are skipped.
/// Test: `a_handler_body_holds_only_allowlisted_commands_13972`.
#[derive(Default)]
struct Grammar {
    state: State,
    /// The `case` blocks open.
    open: usize,
}

impl Grammar {
    /// Read one line; `false` when it leaves the allowlist.
    fn line(&mut self, line: &str) -> bool {
        if line.trim_start().starts_with('#') {
            return true;
        }
        let Some((words, marks)) = words_and_marks(line) else {
            return false;
        };
        if !words
            .iter()
            .zip(&marks)
            .all(|(word, mark)| self.word(word, mark))
        {
            return false;
        }
        match self.state {
            State::Subject | State::In => false,
            State::Pattern => true,
            _ => {
                self.state = State::Start;
                true
            }
        }
    }

    /// Read one word; `mark` is `word` with each quoted character read as
    /// `\u{1}`.
    fn word(&mut self, word: &str, mark: &str) -> bool {
        let plain = word == mark;
        // #13972: a quoted keyword fails closed, however the shell reads it.
        if !plain && matches!(word, "case" | "in" | "esac") {
            return false;
        }
        let keyword = |name: &str| plain && word == name;
        match self.state {
            State::Subject => {
                self.state = State::In;
                return plain_text(word);
            }
            State::In => {
                self.state = State::Pattern;
                return keyword("in");
            }
            State::Pattern if keyword("esac") => return self.close(),
            State::Pattern => {
                // The shell ends the pattern at its first unquoted `)`.
                self.state = State::Start;
                let text = word.strip_suffix(')').filter(|_| mark.ends_with(')'));
                return text.is_some_and(|text| !text.is_empty() && plain_text(text));
            }
            _ => {}
        }
        if keyword(";;") && self.open > 0 {
            self.state = State::Pattern;
            return true;
        }
        if keyword(";") {
            let ended = self.state != State::Start;
            self.state = State::Start;
            return ended;
        }
        match self.state {
            State::Start if keyword("case") => {
                (self.open, self.state) = (self.open + 1, State::Subject);
                true
            }
            State::Start if keyword("esac") => self.close(),
            State::Start if plain && DECLARATION_WORDS.contains(&word) => {
                self.state = State::Declare;
                true
            }
            // #13972: `echo hi`, `printf %s x` and `:`.
            State::Start if plain && HANDLER_WORDS.contains(&word) => {
                self.state = State::Args;
                true
            }
            State::Args => plain_text(word),
            State::Start | State::Assign => {
                self.state = State::Assign;
                assignment(word, mark)
            }
            State::Declare => (plain && is_shell_name(word)) || assignment(word, mark),
            _ => false,
        }
    }

    /// Close the innermost `case`; `false` when none is open.
    fn close(&mut self) -> bool {
        let Some(open) = self.open.checked_sub(1) else {
            return false;
        };
        (self.open, self.state) = (open, State::End);
        true
    }

    /// Whether the body ended outside every `case`.
    fn done(&self) -> bool {
        self.open == 0 && self.state == State::Start
    }
}

/// Whether `word` is `NAME=value` with the name and `=` unquoted (`mark`
/// is `word` with each quoted character read as `\u{1}`) and the value
/// [`plain_text`].
fn assignment(word: &str, mark: &str) -> bool {
    let Some((name, value)) = word.split_once('=') else {
        return false;
    };
    let unquoted = mark
        .strip_prefix(name)
        .is_some_and(|rest| rest.starts_with('='));
    unquoted && is_shell_name(name) && plain_text(value)
}

/// Whether `text` expands only `$NAME` and `${NAME}`: no substitution,
/// arithmetic, process substitution, subscript, brace list, redirect or
/// control operator, and no other `$` form.
fn plain_text(text: &str) -> bool {
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        rest = &rest[c.len_utf8()..];
        if "`()[]{}<>;&|\\".contains(c) {
            return false;
        }
        if c != '$' {
            continue;
        }
        let name = match rest.strip_prefix('{') {
            Some(inner) => {
                let Some((name, after)) = inner.split_once('}') else {
                    return false;
                };
                rest = after;
                name
            }
            None => {
                let end = rest
                    .find(|c: char| !(c == '_' || c.is_ascii_alphanumeric()))
                    .unwrap_or(rest.len());
                let (name, after) = rest.split_at(end);
                rest = after;
                name
            }
        };
        if !is_shell_name(name) {
            return false;
        }
    }
    true
}

/// `text` as [`marks_of`] reads it, when it holds a `)` and its quotes can be
/// read (#13972).
pub(crate) fn live_lines(text: &str) -> Option<String> {
    text.contains(')').then(|| live::live_text(text)).flatten()
}

/// The marks of `line`'s `words`: read in `live`, the [`live_lines`] of the
/// `text` around `line`, else from the line alone.
/// Test: `a_quoted_message_line_sources_no_file_13972`.
pub(crate) fn marks_of(
    live: Option<&str>,
    text: &str,
    line: &str,
    words: &[String],
) -> Option<Vec<String>> {
    live.and_then(|live| live::marks_in(live, text, line, words))
        .or_else(|| super::line_marks(line, words))
}

/// `line`'s words, unquoted, beside the same words with each quote and each
/// quoted character read as `\u{1}`: a word is the same in both when no part
/// of it is quoted. `None` when the quotes do not close, the lexer refuses
/// either, or the two cut `line` differently.
pub(super) fn words_and_marks(line: &str) -> Option<(Vec<String>, Vec<String>)> {
    let quotes = QuoteScan::new(line);
    if !quotes.balanced {
        return None;
    }
    let marked: String = line
        .char_indices()
        .map(|(at, c)| if quotes.is_unquoted(at) { c } else { '\u{1}' })
        .collect();
    let (words, marks) = (tokenize(line).ok()?, tokenize(&marked).ok()?);
    (words.len() == marks.len()).then_some((words, marks))
}

#[cfg(test)]
mod tests {
    use super::{UnseenReads, unseen_text_order};

    /// #13972: the answer for a segment is the one a full read of it gives,
    /// whatever clear text was read before it, and only the first is marked.
    #[test]
    fn a_segment_answer_matches_the_full_read_13972() {
        let shared = UnseenReads::default();
        let rows = [
            "echo a.b",
            "echo eval a",
            "nohup bash -c 'echo eval; echo a.'",
            "trap 'echo hi' EXIT",
            "cat <<E\n. ./x.sh\nE",
            "git commit -m \"one\n(two).\nthree\"",
            "nohup eval nohup eval echo a",
            "eval 'echo a'",
            ". ./x.sh",
            "bash -c 'echo a; . ./x.sh'",
            "nohup eval nohup eval . ./x.sh",
            "trap 'cd x' EXIT",
            "alias h='cd x'",
            "bash <<E\n. ./x.sh\nE",
        ];
        for row in rows {
            let full = unseen_text_order(row).is_some();
            let alone = UnseenReads::default();
            assert_eq!(alone.first_in(row), full, "{row:?}");
            // A second read answers from what the first one kept.
            assert!(!alone.first_in(row), "{row:?}");
            if !full {
                assert!(!shared.first_in(row), "{row:?}");
            }
        }
        assert!(shared.first_in("nohup eval . ./x.sh"));
        assert!(!shared.first_in(". ./x.sh"), "a later segment is marked");
    }
}
