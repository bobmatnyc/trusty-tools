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
//! [`in_unread_bodies`], for the bodies the scanner does not model.
//! Architect ruling on #14108: reading a body refuses a write only when its
//! destination resolves to a protected file or is a literal path into a
//! protected directory. Under [`reads_bodies`] the trust-anchor rule therefore
//! refuses no destination it cannot place, and the PM rule no `sed -i`.
//! Test: `brace_bodies_tests.rs`; verdicts in
//! `pm_guard_trust_anchor_brace_body_tests.rs`.

use std::cell::Cell;

use super::brace_bodies::{quote_end, without_heredoc_data};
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

fn read_again<R>(command: &str, reading: Reading, judge: impl FnOnce() -> Option<R>) -> Option<R> {
    if READING.get().is_some() || !worth_reading(command) {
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

/// Whether `command` could hold a body, and is small or names a write.
///
/// What: reads the raw text with quotes and `\` dropped, so a body inside
/// `bash -c '…'` counts, as does each word [`unread_cuts`] cuts after. It
/// answers `true` for much that holds no body; that costs a second reading and
/// changes no verdict.
/// Test: `a_large_command_is_read_again_only_for_a_write_14108`,
/// `a_large_command_with_do_is_read_again_only_for_a_write_14108`,
/// `an_unquoted_write_after_do_then_or_else_is_denied_14108`.
fn worth_reading(command: &str) -> bool {
    let bare = command.replace("\\\n", "").replace(['\'', '"', '\\'], "");
    let names = |list: &[&str]| {
        bare.split(|c: char| !c.is_ascii_alphanumeric())
            .any(|word| list.contains(&word))
    };
    // `$'…'` may spell any word.
    let body = bare.contains('{')
        || bare.contains("()")
        || bare.contains("( )")
        || command.contains("$'")
        || names(HEADS)
        || names(&["do", "then", "else"]);
    body && (command.len() <= LARGE || bare.contains('>') || names(WRITERS))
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
    crate::commands::pm_guard_work_budget::spend(command.len());
    let text = without_heredoc_data(command);
    let bytes = text.as_bytes();
    let ends = |i: usize| {
        bytes
            .get(i)
            .is_none_or(|b| b.is_ascii_whitespace() || b";&|()<>".contains(b))
    };
    let (mut cuts, mut parameters, mut i) = (Vec::new(), 0usize, 0);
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
            b'}' if ends(i + 1) => cuts.extend([i, i + 1]),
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
    cuts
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
    if reading == Reading::Everything {
        return Ok(literal_only(writes));
    }
    writes.iter_mut().for_each(spell_home);
    Ok(writes)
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
        AnchorWrite::ProgramDir { dirs, unread } => {
            *unread = false;
            dirs.retain(|dir| is_literal(dir));
            !dirs.is_empty()
        }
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
