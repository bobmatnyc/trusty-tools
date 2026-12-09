//! The deny text for a write target the trust-anchor guard cannot place
//! (#8878, #8454, #12322).
//!
//! Why: the #8878 text ("Spell the path out literally") named neither the
//! token the guard did not evaluate nor a form that passes, so agents retried
//! the same call shape, about 100 denials a day (#12322). Owner ruling Dh1
//! keeps the rule and changes only this text.
//! What: [`Anchors::unknown_reason`] keeps the #8454 text for a literal file
//! name. For an expanded one it names each unevaluated token in the final
//! component, the target, and the target with those tokens replaced by a
//! literal name. The segment splitter hollows a `$(…)` or backtick body; the
//! text restores it from the raw command so it reads as the caller wrote it.
//! Text only: no verdict reads anything here.
//! Test: `a_variable_file_name_deny_names_the_token_and_a_passing_form`,
//! `a_variable_with_a_suffix_deny_names_the_token_and_a_passing_form`,
//! `a_command_substitution_deny_names_the_token_and_a_passing_form`,
//! `egress_anchor_protected_name_in_an_unknown_directory_names_the_retry`.

use super::names::close;
use super::{Anchors, REMEDY, has_shell_pattern};
use crate::commands::pm_guard_bash::opaque_dest;

/// The literal name the passing form puts in place of the tokens.
const PASSING_NAME: &str = "file1";

impl Anchors {
    /// The deny for a target whose directory the guard cannot place.
    ///
    /// #8454 (Bob ruling Ded): when the file name is literal, the deny is only
    /// the unknown directory, so the text says the name is protected and asks
    /// for the absolute path. #12322: otherwise the text names the token and
    /// one form that passes ([`Self::expansion_reason`]); a name with no token
    /// (`.`, `..`, empty) keeps the #8878 text.
    pub(super) fn unknown_reason(&self, target: &str) -> String {
        let name = target
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or(target);
        let literal = !matches!(name, "" | "." | "..") && !has_shell_pattern(name);
        if literal && !name.starts_with('~') {
            return format!(
                "Trust-anchor write denied (#8878, #8454): `{target}` matches a protected name in \
                 a directory the guard cannot place (after a `cd`, or behind an expansion). Retry \
                 with the absolute path. {REMEDY}"
            );
        }
        // #12322: name the unevaluated token, as written, and one passing form.
        let shown = self
            .command
            .as_deref()
            .and_then(|command| restore_bodies(target, command))
            .unwrap_or_else(|| target.to_owned());
        self.expansion_reason(&shown).unwrap_or_else(|| {
            format!(
                "Trust-anchor write denied (#8878): `{target}` depends on a shell expansion, glob, \
                 `~user` or `cd` the guard does not evaluate, and its file name could name a trust \
                 anchor. Spell the path out literally. {REMEDY}"
            )
        })
    }
}

impl Anchors {
    /// The #12322 deny for `target`, or `None` when its final component holds
    /// no token.
    ///
    /// What: names each distinct token in the final component and the target,
    /// then shows the first passing form [`Self::could_be`] clears: the span
    /// from the first token to the last replaced by [`PASSING_NAME`], then that
    /// with the rest of the name dropped (a `.json` or `.grant` ending is
    /// itself refused), then [`PASSING_NAME`] alone in the target's directory.
    /// When none clears, the text shows no example.
    /// Test: `a_json_suffix_with_live_records_shows_a_form_that_passes`,
    /// `a_protected_extension_suffix_shows_a_form_that_passes`.
    fn expansion_reason(&self, target: &str) -> Option<String> {
        let chars: Vec<char> = target.chars().collect();
        let (name_start, spans) = name_spans(&chars);
        let (&(first, _), &(_, last)) = (spans.first()?, spans.last()?);
        let mut tokens: Vec<String> = Vec::new();
        for &(start, end) in &spans {
            let token = format!("`{}`", chars[start..end].iter().collect::<String>());
            if !tokens.contains(&token) {
                tokens.push(token);
            }
        }
        let text = |range: std::ops::Range<usize>| chars[range].iter().collect::<String>();
        let (head, tail, dir) = (text(0..first), text(last..chars.len()), text(0..name_start));
        // #12322 fix round: never show a form the name rule itself refuses.
        let passing = [
            format!("{head}{PASSING_NAME}{tail}"),
            format!("{head}{PASSING_NAME}"),
            format!("{dir}{PASSING_NAME}"),
        ]
        .into_iter()
        // #12419: judged as the deny judged the target.
        .find(|form| !self.could_be_unplaced(form) && !self.unresolved_form(target, form));
        let example = match passing {
            Some(form) => format!(", such as `{form}`"),
            None => " that is not a trust-anchor name".to_owned(),
        };
        Some(format!(
            "Trust-anchor write denied (#8878, #12322): the guard does not evaluate {} in \
             `{target}`, so its file name could name a trust anchor. A form that passes: a \
             literal file name, one write per file{example}; unroll a loop into one literal \
             absolute path per write. {REMEDY}",
            tokens.join(", ")
        ))
    }
}

impl Anchors {
    /// Whether the retry with `form` in place of `target` is refused because
    /// its destination cannot be resolved (#12322, ruling A).
    ///
    /// What: [`opaque_dest`] on the command with `target` replaced; with no
    /// command holding `target`, a form starting with an expansion other than
    /// `$HOME` counts as refused.
    /// Test: `a_variable_file_name_deny_names_the_token_and_a_passing_form`,
    /// `an_unassigned_directory_deny_shows_no_variable_form_12322`.
    fn unresolved_form(&self, target: &str, form: &str) -> bool {
        match self.command.as_deref() {
            Some(command) if command.contains(target) => {
                opaque_dest(&command.replace(target, form)).is_some()
            }
            _ => {
                form.starts_with(['$', '`'])
                    && !["$HOME/", "${HOME}/"].iter().any(|h| form.starts_with(h))
            }
        }
    }
}

/// Where the final component of `chars` starts, and the char spans of the
/// expansions and globs in it.
///
/// What: scans the whole word, so a `/` inside `$(…)`, `${…}`, backticks or
/// `{…}` stays in its token; the final component starts after the last `/`
/// outside a token. Tokens: `$name`, `$1`-style specials, `${…}`, `$(…)`,
/// `` `…` ``, `*`, `?`, `[…]`, `{…}`, and a `~user` opening the component.
/// An unterminated token runs to the end, as in `names::tokens`.
fn name_spans(chars: &[char]) -> (usize, Vec<(usize, usize)>) {
    let ident = |c: &char| *c == '_' || c.is_ascii_alphanumeric();
    let mut spans = Vec::new();
    let (mut name_start, mut i) = (0, 0);
    while let Some(&c) = chars.get(i) {
        let end = match c {
            '/' => {
                spans.clear();
                name_start = i + 1;
                i += 1;
                continue;
            }
            '$' => match chars.get(i + 1) {
                Some('(') => close(chars, i + 2, '(', ')'),
                Some('{') => close(chars, i + 2, '{', '}'),
                Some(next) if ident(next) => {
                    i + 1 + chars[i + 1..].iter().take_while(|c| ident(c)).count()
                }
                Some(_) => i + 2,
                None => i + 1,
            },
            '`' => chars[i + 1..]
                .iter()
                .position(|&c| c == '`')
                .map_or(chars.len(), |n| i + n + 2),
            '[' => chars[i + 1..]
                .iter()
                .position(|&c| c == ']')
                .map_or(i + 1, |n| i + n + 2),
            '{' => close(chars, i + 1, '{', '}'),
            '*' | '?' => i + 1,
            '~' if i == name_start => chars[i..]
                .iter()
                .position(|&c| c == '/')
                .map_or(chars.len(), |n| i + n),
            _ => {
                i += 1;
                continue;
            }
        };
        spans.push((i, end));
        i = end;
    }
    (name_start, spans)
}

/// `hollow` with each emptied `$()` or ``` `` ``` body put back from
/// `command`, or `None` when it has none or no spelling in `command` fits.
///
/// What: splits `hollow` at each emptied body and finds the first place in
/// `command` where its literal pieces occur in order, each body filled by a
/// balanced `$(…)` or a `` `…` `` run.
fn restore_bodies(hollow: &str, command: &str) -> Option<String> {
    let hollow: Vec<char> = hollow.chars().collect();
    let mut parts: Vec<(&[char], Option<char>)> = Vec::new();
    let (mut from, mut i) = (0, 0);
    while i < hollow.len() {
        let body = if hollow[i..].starts_with(&['$', '(', ')']) {
            Some(('(', 3))
        } else if hollow[i..].starts_with(&['`', '`']) {
            Some(('`', 2))
        } else {
            None
        };
        match body {
            Some((kind, len)) => {
                parts.push((&hollow[from..i], Some(kind)));
                i += len;
                from = i;
            }
            None => i += 1,
        }
    }
    if parts.is_empty() {
        return None;
    }
    parts.push((&hollow[from..], None));
    let command: Vec<char> = command.chars().collect();
    (0..command.len()).find_map(|start| {
        let end = match_from(&command, start, &parts)?;
        Some(command[start..end].iter().collect())
    })
}

/// The end of `parts` matched in `command` from `at`, or `None`.
fn match_from(command: &[char], mut at: usize, parts: &[(&[char], Option<char>)]) -> Option<usize> {
    for &(literal, body) in parts {
        if !command[at..].starts_with(literal) {
            return None;
        }
        at += literal.len();
        at = match body {
            None => at,
            Some('(') if command[at..].starts_with(&['$', '(']) => close(command, at + 2, '(', ')'),
            Some('`') if command.get(at) == Some(&'`') => command[at + 1..]
                .iter()
                .position(|&c| c == '`')
                .map(|n| at + n + 2)?,
            Some(_) => return None,
        };
    }
    Some(at)
}
