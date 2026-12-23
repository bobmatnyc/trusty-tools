//! Whether code the guard does not read may move the directory a relative
//! write starts in (#13972).
//!
//! Why: a sourced file, zsh glob-qualifier code, an `eval`, or a trap or
//! alias body can change directory before a relative write, so the write was
//! judged in a directory the shell may have left (`. ./x.sh; tee config.toml`).
//! What: [`unseen_writes`] gives such a command an [`AnchorWrite::Unseen`]
//! mark, after which the trust-anchor rule refuses every write that starts in
//! the working directory (AC1). Architect ruling 12-22 04:00Z (AC6): a trap or
//! alias body is unseen code unless [`body_is_clear`] accepts it, as a sourced
//! body is. Architect ruling (Design A): the command's one sourced file, named by
//! a literal `~/`, `$HOME/` or absolute path with no `..` in a command that
//! binds no `HOME`, is read by the #8879 reader; [`source_clears`] clears the
//! mark when no write in the command can name that file and every command in
//! its body is on an allowlist ([`Grammar`]: assignments, `export`-style
//! declarations, `case`). #13972 second round: the allowlist replaced a
//! denylist of command words. Every read error keeps the mark. No name is
//! trusted without its body being read; a venv `activate` file fails closed.
//! Residual: the file can change between this read and the run. A wrapper
//! directory the guard reads in full (`env -C DIR`) keeps the #12419
//! placement for its own program's writes only (#13972 fix round).
//! Test: `pm_guard_trust_anchor_unseen_dir_tests.rs`.

use std::path::{Component, Path};

use super::super::{Assigned, is_shell_name, qualifier};
use crate::commands::pm_guard_bash::heredoc::HeredocBodies;
use crate::commands::pm_guard_bash::shell_lex::QuoteScan;
use crate::commands::pm_guard_bash::write_targets::blank_data_bodies;
use crate::commands::pm_guard_bash::{AnchorWrite, split_heredoc_bodies, tokenize};
use crate::commands::pm_guard_secret_script_read::{Body, read_script};
use crate::commands::pm_guard_trust_anchor_paths::{Placed, dequote, has_shell_pattern, place};

/// The roots a sourced operand may start with to be read.
const OPERAND_ROOTS: [&str; 4] = ["~/", "$HOME/", "${HOME}/", "/"];

/// The [`AnchorWrite::Unseen`] mark for `command`, or `None` when it runs no
/// code the guard does not read.
///
/// What: a mark when `command`, wrapped strings included, holds a `.`,
/// `source` or `eval` in command position, a trap or alias body that
/// [`body_is_clear`] refuses, or qualifier text. The mark holds the sourced
/// operand only when that file is the one unseen code, its operand is literal
/// ([`literal_operand`]), no operand text is quoted against expansion, and
/// the command binds no `HOME`. #13972 review (HIGH 1, HIGH 2): and only
/// when the source is the command's first command ([`runs_first`]), the
/// file's name appears once in the command ([`names_once`]), and the command
/// holds no `trap`, `alias` or `eval` text (PM ruling), so no earlier write
/// the guard does not model and no handler's `HOME` reaches the file.
/// Test: `relative_writes_after_unseen_code_are_refused_13972`,
/// `a_write_the_guard_does_not_model_before_a_source_keeps_it_unseen_13972`,
/// `a_trap_or_alias_in_the_command_ends_the_source_exemption_13972`,
/// `a_cd_in_a_trap_or_alias_body_refuses_relative_writes_13972`,
/// `the_exemption_needs_one_literal_source_and_no_home_binding_13972`.
pub(crate) fn unseen_writes(command: &str) -> Option<AnchorWrite> {
    unseen_mark(command).map(|(mark, _)| mark)
}

/// [`unseen_writes`], beside whether the command's order can be trusted:
/// `false` when the unseen code may run before a write written ahead of it,
/// in a loop, a `repeat` or a function body, or as glob-qualifier code
/// (#13972, Architect ruling 12-22 04:19Z).
/// Test: `a_write_before_unseen_code_keeps_its_verdict_13972`,
/// `a_write_before_unseen_code_in_a_loop_is_refused_13972`.
pub(crate) fn unseen_mark(command: &str) -> Option<(AnchorWrite, bool)> {
    let qualifier = qualifier::runs_qualifier_code(command);
    // #13972 fix round 2: the body framing the write readers use, so a
    // `cat` body after `$D …` on its operator line is data here too.
    let text = blank_data_bodies(command, &HeredocBodies::scan(command));
    if !qualifier && !may_hold_unseen(&text) {
        return None;
    }
    let mut assigned = Assigned::default();
    assigned.scan(&text, 0);
    let notes = &assigned.unmodeled;
    // #13972: AC6 counts an `eval` as unseen code.
    let handled = notes.handler_unseen || notes.eval;
    if !qualifier && !handled && notes.sources.is_empty() {
        return None;
    }
    // The lexer drops quotes, so `'~/x'` and `~/x` read alike: refuse both.
    let quoted = ["'~", "\"~", "\\~", "'$", "\\$"]
        .iter()
        .any(|form| command.contains(form));
    let alone = !qualifier && !handled && !quoted;
    // #13972 review: the source runs first, alone names its file, and no
    // trap, alias or `eval` can rebind `HOME` before `~` expands.
    let first = runs_first(&text)
        && !["trap", "alias", "eval"]
            .iter()
            .any(|w| command.contains(w));
    let file = match notes.sources.as_slice() {
        [one] if alone && first && assigned.home_scopes.is_empty() => {
            literal_operand(one).filter(|file| names_once(command, file))
        }
        _ => None,
    };
    let ordered = !qualifier && !notes.in_loop;
    Some((AnchorWrite::Unseen(file), ordered))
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
    if qualifier::runs_qualifier_code(command) || !single_quoted_evals(command) {
        return false;
    }
    let mut assigned = Assigned::default();
    assigned.scan(
        &blank_data_bodies(command, &HeredocBodies::scan(command)),
        0,
    );
    let notes = &assigned.unmodeled;
    !notes.handler_unseen && !notes.sourced && notes.sources.is_empty()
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

/// Whether `text` starts with its `.` or `source` word, so no command of it
/// runs before the source (#13972 review, HIGH 1).
fn runs_first(text: &str) -> bool {
    let lead = text.trim_start();
    [". ", ".\t", "source ", "source\t"]
        .iter()
        .any(|word| lead.starts_with(word))
}

/// Whether the last name of the sourced `file` occurs once in `command`: in
/// its operand alone, so no other word can name it (#13972 review, HIGH 1).
fn names_once(command: &str, file: &str) -> bool {
    let name = file.rsplit('/').next().unwrap_or(file);
    !name.is_empty() && command.matches(name).count() == 1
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

/// `word` as a sourced path the guard may read, or `None`.
///
/// What: a root of [`OPERAND_ROOTS`], then literal names: no expansion,
/// quote, glob or `~`. #13972 ruling: a `..` name is refused. A relative
/// operand is refused too: `.` searches `PATH` for a bare name.
/// Test: `the_exemption_needs_one_literal_source_and_no_home_binding_13972`.
fn literal_operand(word: &str) -> Option<String> {
    let word = dequote(word.trim_end_matches([';', '&', '|', ')', '}']));
    let rest = OPERAND_ROOTS
        .iter()
        .find_map(|root| word.strip_prefix(root))?;
    let literal = !rest.is_empty()
        && !rest.contains(['$', '`', '\\', '\'', '"', '~', '{', '}'])
        && !has_shell_pattern(rest)
        && rest.split('/').all(|name| name != "..");
    literal.then_some(word)
}

/// Whether the sourced file `word` names, read now, leaves the shell's
/// directory as it was.
///
/// Why: Architect ruling (Design A) for #13972: `. ~/.cargo/env; cargo build
/// | tee build.log` is allowed, so a file the guard has read is not unseen.
/// What: `word` is placed under `home`. `false` when a write of `writes` can
/// name the file ([`may_write`]), when the #8879 reader cannot read it in
/// full (missing, unreadable, not regular, too large, not text), when it is
/// an executable, and when [`body_is_clear`] refuses its body.
/// Test: `a_sourced_env_file_with_a_clear_body_is_exempt_13972`,
/// `a_written_or_unreadable_sourced_file_is_unseen_code_13972`.
pub(crate) fn source_clears(word: &str, writes: &[AnchorWrite], home: &Path) -> bool {
    let Placed::At(path) = place(word, None, home, true) else {
        return false;
    };
    let names: Vec<String> = path
        .components()
        .filter_map(|part| match part {
            Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    if writes.iter().any(|write| may_write(write, &names)) {
        return false;
    }
    matches!(read_script(&path), Ok(Body::Script(body)) if body_is_clear(&body))
}

/// Whether `write` can replace the file whose path holds `names`: a written
/// word whose last name is one of them, or one the guard cannot read as a
/// literal path.
fn may_write(write: &AnchorWrite, names: &[String]) -> bool {
    let words: Vec<&String> = match write {
        AnchorWrite::File(word)
        | AnchorWrite::Literal(word)
        | AnchorWrite::Source(word)
        | AnchorWrite::Delete(word) => vec![word],
        AnchorWrite::Into {
            dest,
            names: entries,
            ..
        } => std::iter::once(dest).chain(entries).collect(),
        // `xargs cp -t DIR` receives names the command does not show.
        AnchorWrite::IntoUnnamed(_) => return true,
        AnchorWrite::DirChange(_) | AnchorWrite::ProgramDir { .. } | AnchorWrite::Unseen(_) => {
            return false;
        }
    };
    words.into_iter().any(|word| {
        let word = dequote(word);
        let word = word.trim_end_matches('/');
        let last = word.rsplit('/').next().unwrap_or(word);
        word.contains(['$', '`'])
            || has_shell_pattern(word)
            || last.starts_with('~')
            || names.iter().any(|name| name.eq_ignore_ascii_case(last))
    })
}

/// Whether a sourced `body` leaves the shell's directory as it was.
///
/// What: `false` for qualifier text; for a backslash or a here-document
/// anywhere; for a line whose quotes do not close or that the lexer cannot
/// read; and for a body [`Grammar`] does not accept. Reading too much only
/// keeps the mark.
/// #13972 fix round: `c\`, newline, `d` is `cd` once the shell joins the
/// lines, and the lexer drops a backslash, so any backslash fails closed. A
/// here-document body would be read as commands, which can open a `case`
/// the shell never runs.
/// Test: `a_sourced_body_with_unseen_code_is_unseen_code_13972`,
/// `a_split_cd_in_a_sourced_body_is_unseen_code_13972`,
/// `a_sourced_body_holds_only_allowlisted_commands_13972`.
pub(super) fn body_is_clear(body: &str) -> bool {
    clear_under(body, false)
}

/// [`body_is_clear`] for a trap or alias body, which may also run `echo`,
/// `printf` and `:` with [`plain_text`] words (#13972, Architect ruling
/// 12-22 04:19Z).
/// Test: `an_echo_or_colon_handler_keeps_a_relative_write_allowed_13972`,
/// `a_cd_after_an_echo_in_a_handler_refuses_a_relative_write_13972`.
pub(super) fn handler_body_is_clear(body: &str) -> bool {
    clear_under(body, true)
}

/// [`body_is_clear`], with the [`HANDLER_WORDS`] accepted when `handler`.
fn clear_under(body: &str, handler: bool) -> bool {
    if qualifier::runs_qualifier_code(body) || body.contains('\\') || body.contains("<<") {
        return false;
    }
    let mut grammar = Grammar {
        handler,
        ..Grammar::default()
    };
    body.lines().all(|line| grammar.line(line)) && grammar.done()
}

/// #13972 ruling 04:19Z: the commands a trap or alias body may also run;
/// none changes directory.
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

/// The allowlist a sourced body is read against.
///
/// Why: #13972 second round (Architect ruling 19:56Z): a denylist of command
/// words left the arguments of any other command unread, so `repeat 1 $a$b
/// /` and `emulate zsh -c "$a$b /"` moved `zsh -f` to `/`.
/// What: every simple command is a plain assignment (`NAME=value`), or a
/// [`DECLARATION_WORDS`] word followed only by `NAME` and `NAME=value` words, and a
/// value holds no expansion but `$NAME` and `${NAME}` ([`plain_text`]).
/// `case WORD in`, `PAT)`, `;;` and `esac` hold such commands, nested
/// included. Commands end at `;`, `;;` or a line end. Anything else fails:
/// another command word, `;&`, `;;&`, `|`, `&&`, a quoted `case`, `in` or
/// `esac`, and a body that ends inside a `case`. Comments and blank lines
/// are skipped.
/// Test: `a_sourced_body_holds_only_allowlisted_commands_13972`,
/// `a_sourced_case_body_follows_the_allowlist_13972`,
/// `the_rustup_env_body_reads_clear_13972`.
#[derive(Default)]
struct Grammar {
    state: State,
    /// The `case` blocks open.
    open: usize,
    /// #13972: a trap or alias body, which may run [`HANDLER_WORDS`].
    handler: bool,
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
            // #13972: `echo hi`, `printf %s x` and `:` in a handler body.
            State::Start if self.handler && plain && HANDLER_WORDS.contains(&word) => {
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
