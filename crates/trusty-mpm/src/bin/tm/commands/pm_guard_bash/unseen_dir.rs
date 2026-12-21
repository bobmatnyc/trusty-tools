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
//! word or qualifier text. Every read error keeps the mark. No name is trusted
//! without its body being read, a venv `activate` file included.
//! Residual: the file can change between this read and the run; a mark does
//! not reach a literal relative write in a command that also runs a program
//! under a wrapper directory the guard reads in full (`env -C DIR`), which
//! keeps the #12419 placement.
//! Test: `pm_guard_trust_anchor_unseen_dir_tests.rs`.

use std::path::{Component, Path};

use super::super::{Assigned, is_shell_name, line_words, qualifier};
use super::{COMMAND_STARTERS, PRECOMMANDS, ends_a_command};
use crate::commands::pm_guard_bash::{AnchorWrite, split_heredoc_bodies};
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
/// What: `false` for qualifier text; for a word that, quotes and backslashes
/// dropped and cut at blanks and shell punctuation, is one of
/// [`UNSEEN_WORDS`]; and for a command word that is computed or a path (`$c`,
/// a backquote, `~/x`, `/x`, `./x`, `..`), which a variable or zsh `AUTO_CD`
/// can turn into a `cd`. Reading too much only keeps the mark.
/// Test: `a_sourced_body_with_unseen_code_is_unseen_code_13972`.
fn body_is_clear(body: &str) -> bool {
    !qualifier::runs_qualifier_code(body)
        && body.lines().all(|line| line_is_clear(&line_words(line)))
}

/// [`body_is_clear`] for one line's `words`.
fn line_is_clear(words: &[String]) -> bool {
    let cut = |c: char| c.is_whitespace() || ";&|(){}[]=<>,`".contains(c);
    let mut command = true;
    for raw in words {
        let word: String = raw
            .chars()
            .filter(|c| !matches!(c, '\'' | '"' | '\\'))
            .collect();
        if word.split(cut).any(|part| UNSEEN_WORDS.contains(&part)) {
            return false;
        }
        if command && word.starts_with(['$', '`', '~', '/', '.']) {
            return false;
        }
        let assignment = word
            .split_once('=')
            .is_some_and(|(name, _)| is_shell_name(name.trim_end_matches('+')));
        let keeps = assignment
            || COMMAND_STARTERS.contains(&word.as_str())
            || PRECOMMANDS.contains(&word.as_str());
        command = (command && keeps) || ends_a_command(raw) || raw.ends_with(')');
    }
    true
}
