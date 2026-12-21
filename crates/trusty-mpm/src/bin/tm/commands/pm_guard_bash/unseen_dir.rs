//! Whether code the guard does not read may move the directory a relative
//! write starts in (#13972).
//!
//! Why: a sourced file, zsh glob-qualifier code, or a `cd` in a trap or alias
//! body can change directory before a relative write, so the write was judged
//! in a directory the shell may have left (`. ./x.sh; tee config.toml`).
//! What: [`unseen_writes`] gives such a command an [`AnchorWrite::Unseen`]
//! mark, which the trust-anchor rule reads as a `cd` the command does not
//! show. Architect ruling (Design A): the command's one sourced file, named by
//! a literal `~/`, `$HOME/` or absolute path with no `..` in a command that
//! binds no `HOME`, is read by the #8879 reader; [`source_clears`] clears the
//! mark when no write in the command can name that file and its body holds no
//! directory change, handler, alias, source, `eval`, `exec`, computed command
//! word, function definition or qualifier text. Every read error keeps the
//! mark. No name is trusted without its body being read, a venv `activate`
//! file included.
//! Residual: the file can change between this read and the run. A wrapper
//! directory the guard reads in full (`env -C DIR`) keeps the #12419
//! placement for its own program's writes only (#13972 fix round).
//! Test: `pm_guard_trust_anchor_unseen_dir_tests.rs`.

use std::path::{Component, Path};

use super::super::{Assigned, is_shell_name, qualifier};
use super::{COMMAND_STARTERS, PRECOMMANDS, ends_a_command};
use crate::commands::pm_guard_bash::shell_lex::QuoteScan;
use crate::commands::pm_guard_bash::{AnchorWrite, split_heredoc_bodies, tokenize};
use crate::commands::pm_guard_secret_script_read::{Body, read_script};
use crate::commands::pm_guard_trust_anchor_paths::{Placed, dequote, has_shell_pattern, place};

/// The words a clear body may not hold: each changes directory (`chdir` is
/// zsh's `cd`), runs a handler, defines an alias, sources a file or runs
/// text built at run time.
const UNSEEN_WORDS: [&str; 10] = [
    "cd", "chdir", "pushd", "popd", "trap", "alias", "source", ".", "eval", "exec",
];

/// The roots a sourced operand may start with to be read.
const OPERAND_ROOTS: [&str; 4] = ["~/", "$HOME/", "${HOME}/", "/"];

/// The [`AnchorWrite::Unseen`] mark for `command`, or `None` when it runs no
/// code the guard does not read.
///
/// What: a mark when `command`, wrapped strings included, holds a `.` or
/// `source` in command position, a trap or alias body that changes directory
/// or sources a file, or qualifier text. The mark holds the sourced operand
/// only when that file is the one unseen code, its operand is literal
/// ([`literal_operand`]), no operand text is quoted against expansion, and
/// the command binds no `HOME`.
/// Test: `relative_writes_after_unseen_code_are_refused_13972`,
/// `a_cd_in_a_trap_or_alias_body_refuses_relative_writes_13972`,
/// `the_exemption_needs_one_literal_source_and_no_home_binding_13972`.
pub(crate) fn unseen_writes(command: &str) -> Option<AnchorWrite> {
    let qualifier = qualifier::runs_qualifier_code(command);
    if !qualifier && !may_hold_unseen(command) {
        return None;
    }
    let mut assigned = Assigned::default();
    assigned.scan(command, 0);
    let notes = &assigned.unmodeled;
    if !qualifier && !notes.handler_unseen && notes.sources.is_empty() {
        return None;
    }
    // The lexer drops quotes, so `'~/x'` and `~/x` read alike: refuse both.
    let quoted = ["'~", "\"~", "\\~", "'$", "\\$"]
        .iter()
        .any(|form| command.contains(form));
    let alone = !qualifier && !notes.handler_unseen && !quoted;
    let file = match notes.sources.as_slice() {
        [one] if alone && assigned.home_scopes.is_empty() => literal_operand(one),
        _ => None,
    };
    Some(AnchorWrite::Unseen(file))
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
    ["source", "trap", "alias"]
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
/// read; and for a line [`Lines::clear`] refuses. Reading too much only
/// keeps the mark.
/// #13972 fix round: `c\`, newline, `d` is `cd` once the shell joins the
/// lines, and the lexer drops a backslash, so any backslash fails closed. A
/// here-document body would be read as commands, which can open a `case`
/// the shell never runs.
/// Test: `a_sourced_body_with_unseen_code_is_unseen_code_13972`,
/// `a_split_cd_in_a_sourced_body_is_unseen_code_13972`.
fn body_is_clear(body: &str) -> bool {
    if qualifier::runs_qualifier_code(body) || body.contains('\\') || body.contains("<<") {
        return false;
    }
    let mut lines = Lines::default();
    body.lines().all(|line| lines.clear(line))
}

/// Where [`Lines`] stands in a `case` block.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Case {
    /// Reading commands.
    #[default]
    Off,
    /// After `case`: its subject word comes next.
    Subject,
    /// After the subject: `in` comes next.
    In,
    /// Reading an arm's pattern, up to its unquoted `)` or `esac`.
    Pattern,
}

/// The state [`body_is_clear`] carries from one line to the next.
///
/// Why: #13972 fix round: a `case` pattern (`*:"$HOME/.cargo/bin":*)` in
/// rustup's `~/.cargo/env`) stands where a command word stands, and holds a
/// `$`; only a pattern may.
#[derive(Default)]
struct Lines {
    case: Case,
    /// The `case` blocks open.
    open: usize,
}

impl Lines {
    /// Whether `line` leaves the shell's directory as it was.
    ///
    /// What: `false` for a word that, cut at blanks and shell punctuation,
    /// is one of [`UNSEEN_WORDS`]; for a function definition (`()`,
    /// `function`); and for a command word [`literal_command`] refuses. A
    /// `case` subject and pattern are not command words. `case`, `in`,
    /// `esac`, `;;` and a pattern's `)` count only unquoted, and `case` or
    /// `esac` only as the first word of a command; a quoted one is read as
    /// an ordinary word, which keeps every word after it a command word.
    /// Test: `a_sourced_body_with_unseen_code_is_unseen_code_13972`,
    /// `a_split_cd_in_a_sourced_body_is_unseen_code_13972`,
    /// `the_rustup_env_body_reads_clear_13972`.
    fn clear(&mut self, line: &str) -> bool {
        let Some((words, marks)) = words_and_marks(line) else {
            return false;
        };
        let cut = |c: char| c.is_whitespace() || ";&|(){}[]=<>,`".contains(c);
        let (mut command, mut fresh) = (true, true);
        for (word, mark) in words.iter().zip(&marks) {
            let (word, plain) = (word.as_str(), word == mark);
            if word.split(cut).any(|part| UNSEEN_WORDS.contains(&part)) || word.contains("()") {
                return false;
            }
            match self.case {
                Case::Subject => {
                    self.case = Case::In;
                    continue;
                }
                Case::In if plain && word == "in" => {
                    self.case = Case::Pattern;
                    continue;
                }
                Case::In => return false,
                Case::Pattern if plain && word == "esac" => {
                    self.open = self.open.saturating_sub(1);
                    (self.case, command, fresh) = (Case::Off, false, false);
                    continue;
                }
                Case::Pattern => {
                    // The shell ends the pattern at its first unquoted `)`.
                    if mark.ends_with(')') && word.matches(')').count() == 1 {
                        (self.case, command, fresh) = (Case::Off, true, true);
                    } else if mark.contains(')') {
                        return false;
                    }
                    continue;
                }
                Case::Off => {}
            }
            if self.open > 0 && plain && matches!(word, ";;" | ";&" | ";|") {
                self.case = Case::Pattern;
                continue;
            }
            if command && plain && matches!(word, "case" | "esac") {
                if !fresh || (word == "esac" && self.open == 0) {
                    return false;
                }
                if word == "case" {
                    (self.open, self.case) = (self.open + 1, Case::Subject);
                } else {
                    self.open -= 1;
                }
                (command, fresh) = (false, false);
                continue;
            }
            if command && !literal_command(word) {
                return false;
            }
            let assignment = word
                .split_once('=')
                .is_some_and(|(name, _)| is_shell_name(name.trim_end_matches('+')));
            let keeps =
                assignment || COMMAND_STARTERS.contains(&word) || PRECOMMANDS.contains(&word);
            // `builtin case` and `x=1 case` run a command named `case`.
            fresh = ends_a_command(word) && !matches!(word, "builtin" | "time");
            command = (command && keeps) || ends_a_command(word) || word.ends_with(')');
        }
        true
    }
}

/// `line`'s words, unquoted, beside the same words with each quote and each
/// quoted character read as `\u{1}`: a word is the same in both when no part
/// of it is quoted. `None` when the quotes do not close, the lexer refuses
/// either, or the two cut `line` differently.
fn words_and_marks(line: &str) -> Option<(Vec<String>, Vec<String>)> {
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

/// Whether a command word names one command as written.
///
/// What: #13972 fix round: `false` for an expansion (`$`, `$(`, a
/// backquote), a glob, a brace list, `~`, a path (`/x`, `./x`, `..`), which
/// a value, a file name or zsh `AUTO_CD` can turn into a `cd`, and for
/// `function`. A lone `[`, `[[`, `{` or `}` is read as written.
/// Test: `a_split_cd_in_a_sourced_body_is_unseen_code_13972`.
fn literal_command(word: &str) -> bool {
    let bracket = word.contains(['[', ']']) && !matches!(word, "[" | "[[");
    let brace = word.contains(['{', '}']) && !matches!(word, "{" | "}");
    !(word.contains(['$', '`', '*', '?', '~'])
        || word.starts_with(['/', '.'])
        || bracket
        || brace
        || word == "function")
}
