//! The code a `trap` handler or an alias body holds, and whether the guard can
//! read it (#13941).
//!
//! Why: a handler and an alias body run text that may change any name. When
//! part of that text comes from an expansion, the guard does not see what it
//! runs, so no name the command assigns can be trusted to keep its value.
//! What: [`runs_unread_code`] asks whether an expansion stands where a command
//! word does. [`bodies`] reads the operands from the raw text, because the
//! shell expands a body outside single quotes when it installs it, and
//! [`Assigned::installs_unread_code`] asks whether that expansion can add
//! code. A mark only adds refusals.
//! Test: `pm_guard_trust_anchor_work_dir_tests.rs`
//! (`a_handler_body_the_guard_cannot_read_leaves_assigned_names_unread`,
//! `a_double_quoted_handler_body_with_code_in_a_value_is_unread`,
//! `an_alias_body_the_guard_cannot_read_leaves_assigned_names_unread`,
//! `ordinary_handlers_keep_their_verdict`).

use super::{Assigned, MAX_DEPTH, is_shell_name, line_words, unmodeled};
use crate::commands::pm_guard_work_budget::spend;

/// One operand of `trap` or `alias`, as the shell passes it.
#[derive(Debug, Default)]
pub(super) struct Body {
    /// The text, quotes removed and expansions as written.
    pub(super) text: String,
    /// The part the shell expands when it reads the operand.
    live: String,
}

/// Names whose inherited value is a path of the session, not code.
const PATHS: [&str; 5] = ["PWD", "OLDPWD", "HOME", "TMPDIR", "TMP"];

/// Whether a command word of `body` starts with an expansion or a backtick.
///
/// What: the first word of each line, a word after one that ends a command,
/// starts one or assigns, and any text glued after a control operator.
pub(super) fn runs_unread_code(body: &str) -> bool {
    let dynamic = |text: &str| {
        text.trim_start_matches(['(', '{', ' ', '\t'])
            .starts_with(['$', '`'])
    };
    body.lines().any(|line| {
        let words = line_words(line);
        words.iter().enumerate().any(|(at, word)| {
            (dynamic(word) && unmodeled::in_command_position(&words, at))
                // `2>&$fd` and `>|$f` hold no control operator.
                || word.match_indices([';', '&', '|']).any(|(cut, _)| {
                    !word[..cut].ends_with(['<', '>']) && dynamic(&word[cut + 1..])
                })
        })
    })
}

/// The operands of `trap` that may hold its code; none for a call that installs
/// none: a reset (`-`, one operand), a listing (`-l`, `-p`).
///
/// What: the first operand that is no redirect word. Quotes are gone, so a
/// body can look like a redirect: one that may hold code counts as well.
pub(super) fn trap_bodies<T>(words: Vec<T>, text: impl Fn(&T) -> &str) -> Vec<T> {
    spend(words.len());
    let mut found = Vec::new();
    let mut operands = Vec::new();
    let mut options = true;
    let mut target = false;
    for word in words {
        let written = text(&word);
        if std::mem::take(&mut target) {
            continue;
        }
        if let Some(alone) = unmodeled::redirect_alone(written) {
            target = alone;
            if written.contains([' ', '\t', '\n', ';', '=', '$', '`']) {
                found.push(word);
            }
            continue;
        }
        if options && written.len() > 1 && written.starts_with('-') {
            if written != "--" {
                return found;
            }
            options = false;
            continue;
        }
        options = false;
        operands.push(word);
    }
    // A lone operand names a signal, unless its expansion splits into more.
    let several = operands.len() > 1 || operands.iter().any(|word| text(word).contains('$'));
    let body = operands.into_iter().next().filter(|_| several);
    found.extend(body.filter(|body| text(body) != "-"));
    found
}

/// The bodies every `trap` and `alias` word of `command` installs, read from
/// its raw text.
///
/// What: a word counts wherever it stands, as the lexed reading counts it.
pub(super) fn bodies(command: &str) -> Vec<Body> {
    let mut found = Vec::new();
    for name in ["trap", "alias"] {
        for (at, _) in command.match_indices(name) {
            let before = command[..at].chars().next_back();
            if before.is_some_and(|c| c.is_alphanumeric() || "_-./$".contains(c)) {
                continue;
            }
            let after = command[at + name.len()..].trim_start_matches(['\'', '"']);
            if !after.starts_with([' ', '\t', '\\', '<', '>']) {
                continue;
            }
            let words = operands(after);
            if name == "trap" {
                found.extend(trap_bodies(words, |body: &Body| body.text.as_str()));
            } else {
                // `name=body`; a word with no `=` may expand to one.
                found.extend(words.into_iter().map(|word| Body {
                    text: word.text.split_once('=').map_or("", |(_, b)| b).to_owned(),
                    live: word.live,
                }));
            }
        }
    }
    found
}

/// The words of `text` up to the end of its first command.
fn operands(text: &str) -> Vec<Body> {
    let mut words = Vec::new();
    let mut word: Option<Body> = None;
    let mut double = false;
    let mut read = 0;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        read += 1;
        match c {
            '\\' => match chars.next() {
                Some('\n') | None => {}
                Some(next) => word.get_or_insert_default().text.push(next),
            },
            '"' => {
                double = !double;
                word.get_or_insert_default();
            }
            '\'' if !double => {
                let word = word.get_or_insert_default();
                for next in chars.by_ref().take_while(|&next| next != '\'') {
                    read += 1;
                    word.text.push(next);
                }
            }
            // `$'…'` may spell any character; with an escape it is not read.
            '$' if !double && chars.peek() == Some(&'\'') => {
                chars.next();
                let word = word.get_or_insert_default();
                while let Some(next) = chars.next().filter(|&next| next != '\'') {
                    read += 1;
                    word.text.push(next);
                    if next == '\\' {
                        word.live.push('`');
                        chars.next();
                    }
                }
            }
            ' ' | '\t' if !double => words.extend(word.take()),
            ';' | '&' | '|' | ')' | '\n' if !double => {
                // `2>&1`, `>|f` and `&>f` hold no control operator.
                let redirects = word
                    .as_ref()
                    .is_some_and(|word| word.text.ends_with(['<', '>']))
                    || (c == '&' && chars.peek() == Some(&'>'));
                if !redirects || matches!(c, ';' | ')' | '\n') {
                    break;
                }
                word.get_or_insert_default().text.push(c);
            }
            _ => {
                let word = word.get_or_insert_default();
                word.text.push(c);
                word.live.push(c);
            }
        }
    }
    spend(read);
    words.extend(word);
    words
}

impl Assigned {
    /// Whether what the shell expands in `body` as it installs it can add code
    /// the guard does not read.
    pub(super) fn installs_unread_code(&self, body: &Body) -> bool {
        !self.expands_to_plain_text(&body.live, 0)
    }

    /// Whether every expansion in `text` yields text free of shell syntax: a
    /// number the shell keeps, a session path, a `mktemp` result, or a literal
    /// for which the same holds.
    fn expands_to_plain_text(&self, text: &str, depth: usize) -> bool {
        spend(text.len());
        if text.contains('`') {
            return false;
        }
        text.split('$').skip(1).all(|after| {
            let (name, braced) = match after.strip_prefix('{') {
                Some(inner) => match inner.split_once('}') {
                    Some((name, _)) => (name, true),
                    None => return false,
                },
                None => {
                    let end = after
                        .find(|c: char| c != '_' && !c.is_ascii_alphanumeric())
                        .unwrap_or(after.len());
                    (&after[..end], false)
                }
            };
            if is_shell_name(name) {
                return self.holds_plain_text(name, depth);
            }
            // `$$`, `$!`, `$?`, `$#` and `$-`; a `$` before a blank is text.
            // The first `$` of `$$` stands before the split's empty piece.
            !braced
                && name.is_empty()
                && !after.starts_with(['(', '[', '@', '*', '=', '~', '^', '+', ':'])
        })
    }

    /// Whether `name` holds a value [`Self::expands_to_plain_text`] accepts.
    fn holds_plain_text(&self, name: &str, depth: usize) -> bool {
        let Some(kinds) = self.kinds.get(name) else {
            return PATHS.contains(&name);
        };
        let syntax = [';', '&', '|', '=', '`', ' ', '\t', '\n'];
        depth < MAX_DEPTH
            && kinds.is_read()
            && self.values.get(name).into_iter().flatten().all(|value| {
                !value.contains(syntax) && self.expands_to_plain_text(value, depth + 1)
            })
    }
}
