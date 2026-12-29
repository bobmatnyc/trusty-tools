//! Which rules read a compound command's body, and how (#14108).
//!
//! Why: 2.0.0 cut a command at `;`, `&`, `|` and a newline only. Reading the
//! bodies between those cuts changes what a rule sees, and a rule that did not
//! ask for it (the build lease, the tmux, credential, secret and force-push
//! rules) refused or rewrote commands 2.0.0 left alone.
//! What: the splitters of [`super::brace_bodies`] cut nothing more than 2.0.0
//! did unless a [`Reading`] is on for this thread. The trust-anchor, PM Bash,
//! delete and main-checkout git rules judge a command as 2.0.0 did, then once
//! more through [`in_bodies`]; each refuses when either reading does, so the
//! second one never lifts a refusal. The trust-anchor rule has a third pass,
//! [`in_unread_bodies`], for the bodies the scanner does not model. Each of
//! these passes has a further one that also reads a brace as an argument
//! ([`in_operands`], [`in_unread_operands`]). The PM Bash and delete rules
//! have one more, [`in_groups`], as they read no program behind a `(`.
//! Architect ruling on #14108: reading a body refuses a write only when its
//! destination resolves to a protected file or is a literal path into a
//! protected directory. Under [`reads_bodies`] the trust-anchor rule therefore
//! refuses no destination it cannot place, and the PM rule no `sed -i`.
//! Test: `brace_bodies_tests.rs`; verdicts in
//! `pm_guard_trust_anchor_brace_body_tests.rs`.

use std::cell::Cell;

use super::brace_text::{quote_end, without_heredoc_data};
use super::{AnchorWrite, UnplaceableWrite};
use crate::commands::pm_guard_trust_anchor_paths::{braced_param, dequote, has_shell_pattern};

/// How the segment splitters read a command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reading {
    /// Cut at separators only, as 2.0.0 did.
    Separators,
    /// Cut also where a body the scanner models starts or ends.
    Bodies,
    /// Cut also at [`unread_cuts`]. A piece that does not lex is skipped, and
    /// only a path written out literally counts ([`literal_only`]).
    Everything,
    /// [`Reading::Bodies`], and also with a brace read as an argument. A pass
    /// of its own, so it only adds refusals to the passes before it.
    Operands,
    /// [`Reading::Everything`], and also with a brace read as an argument.
    UnreadOperands,
    /// [`Reading::Bodies`], and also cut around each subshell `( … )`. A pass
    /// of its own: a rule that follows a `cd` would otherwise follow one in a
    /// subshell too, and could judge a later command from the wrong directory.
    Groups,
}

thread_local! {
    /// The reading a rule chose; `None` reads as [`Reading::Separators`].
    static READING: Cell<Option<Reading>> = const { Cell::new(None) };
}

/// Puts the previous reading back, also when a spent budget unwinds.
struct Restore(Option<Reading>);

impl Drop for Restore {
    fn drop(&mut self) {
        READING.set(self.0);
    }
}

/// The reading in force on this thread.
pub(super) fn current() -> Reading {
    READING.get().unwrap_or(Reading::Separators)
}

/// Whether the pass running now reads bodies, so that it may refuse only what
/// the module doc's ruling names.
pub(crate) fn reads_bodies() -> bool {
    current() != Reading::Separators
}

/// Run `judge` with `reading` in force.
pub(crate) fn read_as<T>(reading: Reading, judge: impl FnOnce() -> T) -> T {
    let _restore = Restore(READING.replace(Some(reading)));
    judge()
}

/// `judge` with the bodies of `command` read, or `None` when no second reading
/// is worth its work ([`worth_reading`]) or a reading is already chosen.
pub(crate) fn in_bodies<R>(command: &str, judge: impl FnOnce() -> Option<R>) -> Option<R> {
    read_again(command, Reading::Bodies, judge)
}

/// [`in_bodies`], with a cut at everything that may start a body.
pub(crate) fn in_unread_bodies<R>(command: &str, judge: impl FnOnce() -> Option<R>) -> Option<R> {
    read_again(command, Reading::Everything, judge)
}

/// [`in_bodies`], with a brace also read as an argument (#14108).
///
/// Why: a shell reads some braces as arguments, and the guard cannot tell
/// which shell reads the command. The words after such a brace belong to the
/// command before it.
/// Test: `a_brace_argument_hides_no_destination_14108`,
/// `a_brace_argument_hides_no_git_verb_14108`.
pub(crate) fn in_operands<R>(command: &str, judge: impl FnOnce() -> Option<R>) -> Option<R> {
    if !may_hold_brace_argument(command) {
        return None;
    }
    read_again(command, Reading::Operands, judge)
}

/// [`in_unread_bodies`], with a brace also read as an argument (#14108).
pub(crate) fn in_unread_operands<R>(command: &str, judge: impl FnOnce() -> Option<R>) -> Option<R> {
    if !may_hold_brace_argument(command) {
        return None;
    }
    read_again(command, Reading::UnreadOperands, judge)
}

/// [`in_bodies`], with each subshell's commands read by themselves (#14108).
/// Test: `a_command_in_round_brackets_is_judged_as_written_plainly_14108`,
/// `round_brackets_that_hold_no_command_keep_their_verdict_14108`.
pub(crate) fn in_groups<R>(command: &str, judge: impl FnOnce() -> Option<R>) -> Option<R> {
    read_again(command, Reading::Groups, judge)
}

fn read_again<R>(command: &str, reading: Reading, judge: impl FnOnce() -> Option<R>) -> Option<R> {
    if READING.get().is_some() || !worth_reading(command, reading) {
        return None;
    }
    read_as(reading, judge)
}

/// The longest command read again whatever it holds. A longer one is read
/// again only when it names a write or a delete: 2.0.0 already spends most of
/// a call's work budget on a 2 MB command, and a second reading must not make
/// a large harmless one run out.
const LARGE: usize = 256 * 1024;

/// Words that start a compound command or carry a body.
const HEADS: &[&str] = &[
    "repeat", "for", "foreach", "select", "while", "until", "if", "case", "function", "always",
    "trap",
];

/// Programs that write, move or delete a file, or run text that may.
const WRITERS: &[&str] = &[
    "tee", "cp", "mv", "ln", "install", "dd", "sed", "touch", "tar", "curl", "rsync", "truncate",
    "chmod", "chown", "chgrp", "rm", "rmdir", "unlink", "find", "xargs", "git", "eval",
];

/// Programs the PM Bash rule refuses beside those.
const REFUSED: &[&str] = &["make", "pytest", "npm", "patch", "wget", "awk"];

/// Whether `command` could hold what `reading` reads, and is small or names a
/// write.
///
/// What: reads the raw text with quotes and `\` dropped, so a body inside
/// `bash -c '…'` counts, as does each word [`unread_cuts`] cuts after. It
/// answers `true` for much that holds no body; that costs a second reading and
/// changes no verdict. For [`Reading::Groups`] any `(` counts but that of
/// `$(`, whose body is judged by the rules that lift it.
/// Test: `a_large_command_is_read_again_only_for_a_write_14108`,
/// `a_large_command_with_a_subshell_is_read_again_for_a_refused_program_14108`,
/// `a_large_command_with_do_is_read_again_only_for_a_write_14108`,
/// `an_unquoted_write_after_do_then_or_else_is_denied_14108`.
fn worth_reading(command: &str, reading: Reading) -> bool {
    let bare = command.replace("\\\n", "").replace(['\'', '"', '\\'], "");
    let names = |list: &[&str]| {
        bare.split(|c: char| !c.is_ascii_alphanumeric())
            .any(|word| list.contains(&word))
    };
    if reading == Reading::Groups {
        let mut opens = bare.match_indices('(');
        // `$'…'` may spell any character.
        let group = command.contains("$'") || opens.any(|(at, _)| !bare[..at].ends_with('$'));
        return group
            && (command.len() <= LARGE || bare.contains('>') || names(WRITERS) || names(REFUSED));
    }
    // `$'…'` may spell any word.
    let body = bare.contains('{')
        || has_empty_parens(&bare)
        || command.contains("$'")
        || names(HEADS)
        || names(&["do", "then", "else"]);
    body && (command.len() <= LARGE || bare.contains('>') || names(WRITERS))
}

/// Whether `text` holds a `(` and its `)` with nothing but blanks between them.
/// Test: `a_function_head_with_any_blanks_is_a_body_14108`.
fn has_empty_parens(text: &str) -> bool {
    text.match_indices('(')
        .any(|(at, _)| text[at + 1..].trim_start().starts_with(')'))
}

/// Whether a brace of `command` may be an argument, so that the readings of
/// [`in_operands`] may differ from those before it.
///
/// What: reads the text of quotes too, as a `bash -c '…'` holds a command. A
/// `}` that starts a statement is none, nor is a brace closed in its own word;
/// a `{` is one only in a condition or behind another start. In doubt, as for a
/// `}` in a word with a quote, an escape or a nested brace, it answers `true`,
/// which costs two readings more.
/// Test: `only_a_brace_that_may_be_an_argument_is_read_again_14108`.
fn may_hold_brace_argument(command: &str) -> bool {
    // `$'…'` may spell any character.
    if command.contains("$'") {
        return true;
    }
    let bare = command.replace("\\\n", "").replace(['\'', '"', '\\'], "");
    let starts = bare
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|word| {
            matches!(
                word,
                "if" | "elif" | "while" | "until" | "do" | "then" | "else"
            )
        });
    // Of the current word: open braces, a `}` past them, its length; whether it
    // starts with that `}`, holds any `}`, and may be read in two ways.
    let (mut depth, mut closes, mut length) = (0usize, 0usize, 0usize);
    let (mut leads, mut closed, mut unsure) = (false, false, false);
    // Of the statement: at its first word, behind an open brace.
    let (mut first, mut opened) = (true, false);
    // Between a redirection and its target.
    let mut target = false;
    let mut previous = b';';
    for (i, byte) in command.bytes().chain(*b"\n").enumerate() {
        if target && byte == b'{' {
            return true;
        }
        target = b"<>".contains(&byte)
            || target && (byte.is_ascii_whitespace() || b"&|!-\\()".contains(&byte));
        // `\;`, `>&` and `>|` end no statement.
        let separates = b";&|\n".contains(&byte) && !b"\\<>".contains(&previous);
        if separates || byte.is_ascii_whitespace() || b"()<>".contains(&byte) {
            let syntax = closes == 0 || first && leads && closes == 1;
            let argument = depth > 0 && !first && (starts || opened);
            // `{a}`, but no `{}` and no `{a,b}`.
            let word = &command.as_bytes()[i - length..i];
            let group = word.starts_with(b"{") && word.len() > 2 && !word.contains(&b',');
            if !syntax || argument || closed && (unsure || group || first && !leads) {
                return true;
            }
            opened |= depth > 0;
            first &= length == 0 && !b"()<>".contains(&byte);
            (depth, closes, length) = (0, 0, 0);
            (leads, closed, unsure) = (false, false, false);
            if separates {
                (first, opened) = (true, false);
            }
        } else {
            match byte {
                b'{' => {
                    unsure |= depth > 0;
                    depth += 1;
                }
                b'\'' | b'"' | b'\\' | b'`' => unsure = true,
                b'}' if depth > 0 => {
                    closed = true;
                    depth -= 1;
                }
                b'}' => {
                    closed = true;
                    leads |= length == 0;
                    closes += 1;
                }
                _ => {}
            }
            length += 1;
        }
        previous = byte;
    }
    false
}

/// Where a body [`super::brace_bodies`] does not model may start or end.
///
/// Why: a shell form no one listed must not hide a write to a protected file.
/// What: just past each live `{` that is no parameter, `{}` or closed brace
/// word, just past each live `do`, `then` or `else`, and around each live `}`.
/// Quoted text, comments, here-document data and `${…}` cut nothing. One pass.
/// Test: `an_unlisted_form_hides_no_anchor_write_14108`,
/// `ordinary_commands_keep_their_verdict_14108`.
pub(super) fn unread_cuts(command: &str) -> Vec<usize> {
    let (mut starts, closes) = unread(command);
    starts.extend(closes);
    starts
}

/// [`unread_cuts`] with a brace read as an argument: no cut at a `}`; and of
/// those, only the first after each separator (#14108).
/// Test: `a_brace_argument_in_an_unlisted_form_hides_no_write_14108`.
pub(super) fn unread_starts(command: &str) -> [Vec<usize>; 2] {
    let (starts, _) = unread(command);
    let mut last = 0;
    let firsts = starts.iter().copied().filter(|&at| {
        let first = last == 0 || command[last..at].contains([';', '&', '|', '\n']);
        last = at;
        first
    });
    let firsts = firsts.collect();
    [starts, firsts]
}

/// The offsets [`unread_cuts`] cuts at: past each start, and around each `}`.
fn unread(command: &str) -> (Vec<usize>, Vec<usize>) {
    crate::commands::pm_guard_work_budget::spend(command.len());
    let text = without_heredoc_data(command);
    let bytes = text.as_bytes();
    let ends = |i: usize| {
        bytes
            .get(i)
            .is_none_or(|b| b.is_ascii_whitespace() || b";&|()<>".contains(b))
    };
    let (mut cuts, mut closes) = (Vec::new(), Vec::new());
    let (mut parameters, mut i) = (0usize, 0);
    // The blank-delimited fragment last looked at: its end, its last `}`.
    let mut fragment = (0usize, 0usize);
    while i < bytes.len() {
        let starts = i == 0 || ends(i - 1);
        match bytes[i] {
            b'\\' => i += 1,
            b'\'' | b'"' => {
                i = quote_end(bytes, i);
                continue;
            }
            b'$' if bytes.get(i + 1) == Some(&b'{') => {
                parameters += 1;
                i += 1;
            }
            b'}' if parameters > 0 => parameters -= 1,
            _ if parameters > 0 => {}
            b'#' if starts => {
                i = text[i..].find('\n').map_or(bytes.len(), |n| i + n);
                continue;
            }
            b'{' => {
                if i >= fragment.0 {
                    let (mut end, mut close) = (i, 0);
                    while !ends(end) {
                        if bytes[end] == b'}' {
                            close = end;
                        }
                        end += 1;
                    }
                    fragment = (end, close);
                }
                if fragment.1 > i {
                    // `{}`, `{a,b}`: a word.
                    i = fragment.1;
                } else {
                    cuts.push(i + 1);
                }
            }
            b'}' if ends(i + 1) => closes.extend([i, i + 1]),
            b'd' | b't' | b'e' if starts => {
                let keywords: [&[u8]; 3] = [b"do", b"then", b"else"];
                let found = keywords
                    .iter()
                    .find(|word| bytes[i..].starts_with(word) && ends(i + word.len()));
                if let Some(word) = found {
                    i += word.len();
                    cuts.push(i);
                    continue;
                }
            }
            _ => {}
        }
        i += 1;
    }
    (cuts, closes)
}

/// `found` as the pass running now judges it: unchanged as 2.0.0 reads it; with
/// its bodies read, without a write that cannot be placed; and in the fallback
/// pass only the [`literal_only`] part of that.
///
/// Why: the fallback cuts text that may be no command, so it reports only a
/// protected path it can read, never a destination it cannot.
/// Test: `an_unplaceable_write_in_a_body_keeps_its_verdict_14108`,
/// `a_required_home_in_a_body_is_the_home_14108`.
pub(crate) fn as_read(
    found: Result<Vec<AnchorWrite>, UnplaceableWrite>,
) -> Result<Vec<AnchorWrite>, UnplaceableWrite> {
    let reading = current();
    if reading == Reading::Separators {
        return found;
    }
    let mut writes = found.unwrap_or_default();
    if matches!(reading, Reading::Everything | Reading::UnreadOperands) {
        return Ok(literal_only(writes));
    }
    writes.iter_mut().for_each(spell_home);
    Ok(writes)
}

/// `found`, or none when a body reading cannot place a write: it refuses
/// nothing, and hides no other write.
/// Test: `an_unplaceable_write_in_a_body_keeps_its_verdict_14108`.
pub(super) fn keep<T>(found: Result<Vec<T>, UnplaceableWrite>) -> Result<Vec<T>, UnplaceableWrite> {
    match found {
        Err(_) if reads_bodies() => Ok(Vec::new()),
        found => found,
    }
}

/// Spell a leading `${HOME:?}` or `${HOME:-word}` in `write`'s paths `$HOME`,
/// which the placement rule reads.
fn spell_home(write: &mut AnchorWrite) {
    let spell = |word: &mut String| {
        let bare = dequote(word);
        let Some(braced) = bare.strip_prefix("${") else {
            return;
        };
        if let Some(param) = braced_param(braced).filter(|param| param.name == "HOME") {
            *word = format!("$HOME{}", &braced[param.len..]);
        }
    };
    match write {
        AnchorWrite::File(word)
        | AnchorWrite::Literal(word)
        | AnchorWrite::Source(word)
        | AnchorWrite::IntoUnnamed(word)
        | AnchorWrite::Delete(word)
        | AnchorWrite::Into { dest: word, .. } => spell(word),
        AnchorWrite::DirChange(dirs) | AnchorWrite::ProgramDir { dirs, .. } => {
            dirs.iter_mut().for_each(spell);
        }
        AnchorWrite::Unseen => {}
    }
}

/// The writes and directory changes whose words are written out.
fn literal_only(mut writes: Vec<AnchorWrite>) -> Vec<AnchorWrite> {
    writes.retain_mut(|write| match write {
        AnchorWrite::File(word)
        | AnchorWrite::Literal(word)
        | AnchorWrite::Source(word)
        | AnchorWrite::IntoUnnamed(word)
        | AnchorWrite::Delete(word) => is_literal(word),
        AnchorWrite::Into { dest, names, .. } => {
            names.retain(|name| is_literal(name));
            is_literal(dest)
        }
        AnchorWrite::DirChange(dirs) => {
            dirs.retain(|dir| is_literal(dir));
            !dirs.is_empty()
        }
        // #13972: only the reading of the command as written uses `program`.
        AnchorWrite::ProgramDir { dirs, unread, .. } => {
            *unread = false;
            dirs.retain(|dir| is_literal(dir));
            !dirs.is_empty()
        }
        AnchorWrite::Unseen => false,
    });
    writes
}

/// Whether `word` holds no glob or expansion past a leading `$HOME`.
fn is_literal(word: &str) -> bool {
    let word = dequote(word);
    let rest = ["$HOME", "${HOME}"]
        .iter()
        .find_map(|home| word.strip_prefix(home))
        .filter(|rest| rest.is_empty() || rest.starts_with('/'))
        .unwrap_or(&word);
    !has_shell_pattern(rest)
}
