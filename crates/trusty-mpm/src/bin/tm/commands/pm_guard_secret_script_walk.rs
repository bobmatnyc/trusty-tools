//! The walk that locates every script a command text runs, for
//! `pm_guard_secret_script` (#8879), split out for the 500-SLOC cap (#10566).
//!
//! Why: the script-body rule judges each script a segment runs; #10566 adds
//! the scripts a `$( … )` or backtick body runs — in the argv text and in an
//! unquoted here-document body — which made the walk its own unit.
//! What: [`each_script`] and the pass it runs ([`each_script_in`], [`Walk`]).
//! #10567: the pass reads commands from the tree-sitter-bash adapter
//! (`pm_guard_secret_script_parse.rs`), not from the hand-written lexer.
//! Test: `pm_guard_secret_script_tests.rs`, `pm_guard_secret_script_10566_tests.rs`,
//! `pm_guard_secret_fp_10567_tests.rs`.

use std::path::PathBuf;

use super::operand::resolve_script_operand;
use super::parse::{ParseFailure, Unit, script_units_naming};
use super::{Candidate, Role, Unread, candidates, existing_paths, expand, is_computed};
use super::{fd_pipe_script, is_fd_pipe};
use super::{locate, segment_bases, unresolved};
use crate::commands::pm_guard_bash::MAX_SUBSTITUTION_DEPTH;

/// The callback [`each_script`] hands each located (or unresolved) script.
pub(super) type Judge<'a, T> =
    dyn FnMut(&str, Result<PathBuf, Unread>, Option<&str>, &[PathBuf]) -> Option<T> + 'a;

/// Call `judge` on each located script of `command` until one answers. A
/// script the command runs but whose path cannot be resolved is handed over
/// as an [`Unread`] error ([`unresolved`]).
pub(super) fn each_script<T>(
    command: &str,
    bases: &[PathBuf],
    mut judge: impl FnMut(&str, Result<PathBuf, Unread>, Option<&str>, &[PathBuf]) -> Option<T>,
) -> Option<T> {
    let walk = Walk {
        root: command,
        written: command,
        strict: true,
        own: true,
        subs: true,
    };
    each_script_in(command, bases, walk, 0, &mut judge)
}

/// What one [`each_script_in`] pass reads.
#[derive(Clone, Copy)]
pub(super) struct Walk<'a> {
    /// The text whose stages may write a script ([`unresolved`]).
    pub(super) root: &'a str,
    /// The body as written, before its self-location idioms were resolved:
    /// a lenient pass's literal-word test ([`lenient_unresolved`]).
    pub(super) written: &'a str,
    /// Hand every unresolved script over as an [`Unread`] error. A lenient
    /// pass excuses only a literal script word that is missing (residual 10).
    pub(super) strict: bool,
    /// Judge the scripts the text's own segments run.
    pub(super) own: bool,
    /// Judge the scripts its substitution bodies run (#10566).
    pub(super) subs: bool,
}

/// [`each_script`] over `command`, a substitution body `sub_depth` deep.
///
/// #10567: the text is read by tree-sitter-bash ([`script_units_naming`]), one unit
/// per simple command. A unit outside every substitution is judged with
/// `walk.own`; one inside a `$( … )`, backtick or `<( … )` body (#10566) with
/// `walk.subs`, substitutions before the command that holds them, so the
/// refusal names the script inside. Past [`MAX_SUBSTITUTION_DEPTH`] a body
/// refuses ([`Unread::SubstitutionTooDeep`]). A text the parser cannot read
/// in full refuses ([`Unread::Unparsed`]); a computed command word in a
/// `-c`/`eval` string refuses as [`Unread::ComputedCommand`], judged under
/// that word.
/// Test: `a_computed_command_word_refusal_names_the_rewrite_10567`, `a_script_run_in_a_substitution_is_judged_10566`,
/// `substitutions_nested_past_the_bound_refuse_10566`,
/// `an_unquoted_heredoc_substitution_is_judged_10566`,
/// `every_parse_failure_kind_refuses_10567`.
pub(super) fn each_script_in<T>(
    command: &str,
    bases: &[PathBuf],
    walk: Walk<'_>,
    sub_depth: usize,
    judge: &mut Judge<'_, T>,
) -> Option<T> {
    // #10567: any parse failure refuses; it never reads as "no scripts".
    let units = match script_units_naming(command) {
        Ok(units) => units,
        // #10567: a computed command word gets its own refusal, naming the word.
        Err((ParseFailure::ComputedCommand, Some(word))) => {
            return judge(&word, Err(Unread::ComputedCommand), None, bases);
        }
        Err(_) => return judge(command.trim(), Err(Unread::Unparsed), None, bases),
    };
    for unit in &units {
        if !(if unit.depth == 0 { walk.own } else { walk.subs }) {
            continue;
        }
        if sub_depth + unit.depth > MAX_SUBSTITUTION_DEPTH {
            // #10566: the guard does not follow a body this deep.
            match judge("$( … )", Err(Unread::SubstitutionTooDeep), None, bases) {
                Some(answer) => return Some(answer),
                None => continue,
            }
        }
        if let Some(answer) = judge_unit(unit, bases, walk, judge) {
            return Some(answer);
        }
    }
    None
}

/// Judge the scripts one parsed command runs.
fn judge_unit<T>(
    unit: &Unit,
    bases: &[PathBuf],
    walk: Walk<'_>,
    judge: &mut Judge<'_, T>,
) -> Option<T> {
    let (mut candidates, exact) = candidates(&unit.argv);
    if candidates.is_empty() {
        return None;
    }
    let exact = exact && lexer_saw_the_program(unit);
    let (context, text) = (&*unit.context, unit.text.as_str());
    let seg_bases = segment_bases(context, text, bases);
    // #11276: an assignment the script word reads that cannot be placed.
    if resolve_script_operand(&mut candidates, context, text, &seg_bases)
        && let Some(answer) = judge(text, Err(Unread::Unplaceable), None, &seg_bases)
    {
        return Some(answer);
    }
    for (word, path, interpreter) in locate(&candidates, &seg_bases) {
        if let Some(answer) = judge(&word, Ok(path), interpreter.as_deref(), &seg_bases) {
            return Some(answer);
        }
    }
    // #8879: an unresolvable or missing script fails closed at the top level.
    let why = if walk.strict {
        unresolved(&candidates, &seg_bases, walk.root)
    } else {
        lenient_unresolved(&candidates, &seg_bases, walk.written)
    };
    // #10748: an fd pipe refuses past an inexact prefix too.
    let (word, why) = why?;
    if exact || is_fd_pipe(&expand(&word, &seg_bases)) {
        return judge(&word, Err(why), None, &seg_bases);
    }
    None
}

/// Whether the lexer walk, reading [`Unit::prefix`] in front of the argv as
/// one segment, found this command's scripts exactly (#10567).
///
/// Why: the lexer read `f() { python3 "$X" …` as a program `f()`, so a
/// computed script behind a one-line function header never refused; the
/// seeded Architect scripts rely on that (#10570). What: `true` when the
/// prefix is empty, or when the joined words still yield candidates read
/// exactly. Otherwise an unresolved script is not refused, as before; a
/// script that exists is still judged, and an fd pipe still refuses.
/// Test: `a_one_line_function_keeps_the_lexer_exactness_10567`.
fn lexer_saw_the_program(unit: &Unit) -> bool {
    if unit.prefix.is_empty() {
        return true;
    }
    let joined: Vec<String> = unit
        .prefix
        .split_whitespace()
        .map(str::to_string)
        .chain(unit.argv.iter().cloned())
        .collect();
    let (found, exact) = candidates(&joined);
    exact && !found.is_empty()
}

/// The lenient pass's unresolved script (#10566, residual 10): an
/// interpreter's script or loaded file that does not exist refuses as
/// [`Unread::Unresolvable`] when its word is computed (`"$B"`, a glob,
/// `<(…)`), names a `/dev/fd/` or `/proc/self/fd/` pipe, or was not written
/// literally in the body (a resolved variable). Only a literal word that is
/// missing — prose and here-documents quote code in backticks — allows.
/// Test: `a_computed_script_in_a_body_substitution_refuses_10566`.
fn lenient_unresolved(
    candidates: &[Candidate],
    bases: &[PathBuf],
    written: &str,
) -> Option<(String, Unread)> {
    // #10748: an fd pipe refuses wherever the pre-#10748 probe would have read it.
    if let Some(c) = fd_pipe_script(candidates, bases) {
        return Some((c.word.clone(), Unread::Unresolvable));
    }
    let script = candidates
        .iter()
        .find(|c| c.role == Role::Positional)
        .or_else(|| candidates.iter().find(|c| c.role == Role::Stdin));
    let loaded = candidates.iter().filter(|c| c.role == Role::Loaded);
    // #10672: an operand in doubt may be the script; it is held to the same test.
    let doubtful = candidates.iter().filter(|c| c.role == Role::Doubtful);
    loaded
        .chain(script)
        .chain(doubtful)
        .filter(|c| c.interpreter.is_some() && existing_paths(c.lookup(), bases).is_empty())
        .find(|c| {
            let word = expand(c.lookup(), bases);
            // #10748: one fd-pipe prefix list, shared with the strict path.
            is_computed(&word) || is_fd_pipe(&word) || !written_literally(written, &c.word)
        })
        .map(|c| (c.word.clone(), Unread::Unresolvable))
}

/// Whether `word` appears in `text` as a word of its own — not as the value
/// of an assignment (`B=./b.sh`).
fn written_literally(text: &str, word: &str) -> bool {
    text.match_indices(word).any(|(at, _)| {
        at == 0
            || matches!(
                text.as_bytes()[at - 1],
                b' ' | b'\t' | b'\n' | b'`' | b'(' | b'"' | b'\''
            )
    })
}
