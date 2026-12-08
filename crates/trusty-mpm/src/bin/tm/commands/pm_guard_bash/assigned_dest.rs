//! Write destinations spelled through a variable the same command assigns.
//!
//! Why: the trust-anchor and secret-name rules judge a destination word as it
//! is written, so a destination that names a protected path only through a
//! variable assigned earlier in the command (`S=<path>; echo x > "$S"`) named
//! nothing either rule refuses, while the literal path was refused.
//! What: [`Assigned::of`] collects every `NAME=value` word in the command's
//! shell text (here-document data bodies excluded) and keeps each value it can
//! read literally. [`Assigned::readings`] gives every spelling a word takes
//! with those values substituted. [`with_assigned_readings`] puts, after each
//! write, the same write at each reading, so a caller judges the word as
//! written exactly as before and every resolved spelling as well: a reading
//! can add a refusal and never removes one. Every assignment counts wherever
//! it sits, so a reassignment or a branch adds a reading instead of replacing
//! one. A value the guard cannot read literally (a substitution, a quote left
//! after lexing) adds no reading, which keeps the verdict the written word
//! gets; #12322: the PM's destination that starts with such a variable is
//! then refused by [`opaque_dest`] (`assigned_sources.rs`), a `mktemp` value
//! excepted, and a `for` loop over literal words adds each word as a value.
//! A word with more than [`MAX_READINGS`] readings is
//! [`TOO_MANY_READINGS`], which the trust-anchor rule refuses.
//! Test: `pm_guard_assigned_dest_tests.rs`
//! (`a_variable_destination_resolving_to_an_anchor_is_refused_t8m`,
//! `a_variable_destination_resolving_to_a_secret_name_is_refused_t8m`,
//! `a_variable_destination_inside_a_shell_string_is_refused_t8m`,
//! `an_ordinary_variable_destination_stays_allowed_t8m`).

use std::collections::BTreeMap;

use super::AnchorWrite;
use crate::commands::pm_guard_bash::shell_lex::{WrappedCommand, wrapped_command};
use crate::commands::pm_guard_bash::{
    UnplaceableWrite, split_heredoc_bodies, split_shell_segments_raw, tokenize,
};
use crate::commands::pm_guard_trust_anchor_paths::dequote;

/// The most readings one word may take before the guard stops resolving it.
const MAX_READINGS: usize = 64;

/// How many times a reading is substituted again (`A=/x; S=$A/y`).
const MAX_DEPTH: usize = 4;

/// The write the guard cannot place: a word with too many readings.
pub(crate) const TOO_MANY_READINGS: UnplaceableWrite =
    "a variable the command assigns more values than the guard resolves";

/// The literal values each variable is assigned anywhere in one command.
#[derive(Debug, Default)]
pub(crate) struct Assigned {
    /// Each assigned name and its distinct literal values, in command order.
    values: BTreeMap<String, Vec<String>>,
    /// #12322: each assigned name and the kinds of source it has.
    kinds: BTreeMap<String, sources::Kinds>,
    /// #12322 fix round: whether the command defines `mktemp` itself.
    mktemp_shadowed: bool,
    /// #12322 fix round: each name a `mktemp` in `$TMPDIR` assigns, with the
    /// file name it creates there.
    in_tmpdir: Vec<(String, String)>,
}

impl Assigned {
    /// Every literal `NAME=value` assignment in `command`'s shell text.
    ///
    /// What: reads each line with here-document data bodies blanked, by the
    /// guard's tokenizer, then `shlex`, then blank splitting, so a line no
    /// lexer reads still yields its words. A word counts when it is
    /// `NAME=value` or `NAME+=value` after any leading `(` or `{`; `export`,
    /// `local` and `declare` leave the assignment its own word. `+=` adds the
    /// value appended to each value already seen. The string a `sh -c`,
    /// `bash -c`, `eval` or `xargs` wrapper runs is read the same way, up to
    /// [`MAX_DEPTH`] wrappers deep, as the write readers reach its writes.
    pub(crate) fn of(command: &str) -> Self {
        let mut assigned = Self::default();
        assigned.scan(command, 0);
        // #12322 fix round: a `$TMPDIR` the command sets decides where a
        // default `mktemp` lands, and a `PATH` it sets decides which runs.
        assigned.finish_mktemp();
        assigned
    }

    /// Add the assignments of `command`, then of each wrapped string in it.
    fn scan(&mut self, command: &str, depth: usize) {
        let (text, _) = split_heredoc_bodies(command);
        let mut inners = Vec::new();
        for segment in split_shell_segments_raw(&text) {
            if let WrappedCommand::Inner(inner) = wrapped_command(segment.trim()) {
                inners.push(inner);
            }
        }
        for line in text.lines() {
            let words = line_words(line);
            // #12322: a wrapper's string is read below, not as one assignment.
            for word in words
                .iter()
                .filter(|w| !inners.iter().any(|i| i.trim() == w.trim()))
            {
                self.add(word);
            }
            // #12322: `read`, `for` and the other assigning builtins.
            self.add_line_sources(&words);
        }
        self.add_substitutions(&text);
        if depth >= MAX_DEPTH {
            return;
        }
        // T8m: `bash -c 'S=<path>; echo x > "$S"'` assigns inside the string.
        for inner in inners {
            self.scan(&inner, depth + 1);
        }
    }

    /// Record `word` when it is a literal assignment.
    fn add(&mut self, word: &str) {
        let word = word.trim_start_matches(['(', '{']);
        let Some((left, value)) = word.split_once('=') else {
            return;
        };
        let (name, append) = match left.strip_suffix('+') {
            Some(name) => (name, true),
            None => (left, false),
        };
        if !is_shell_name(name) {
            return;
        }
        let Some(value) = literal_value(value) else {
            // #12322: an unreadable value leaves the name unresolvable.
            self.mark_unreadable(name, value);
            return;
        };
        self.mark_literal(name);
        let slot = self.values.entry(name.to_owned()).or_default();
        let new: Vec<String> = if append {
            slot.iter().map(|v| format!("{v}{value}")).collect()
        } else {
            vec![value]
        };
        for value in new {
            if !slot.contains(&value) {
                slot.push(value);
            }
        }
    }

    /// Add `value` to `name`'s values unless it is there already.
    fn push_value(&mut self, name: &str, value: String) {
        let slot = self.values.entry(name.to_owned()).or_default();
        if !slot.contains(&value) {
            slot.push(value);
        }
    }

    /// Whether the command assigns no literal value at all.
    pub(crate) fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// Every spelling `word` takes with assigned values substituted, `word`
    /// itself excluded; empty when `word` holds no assigned variable.
    ///
    /// What: substitutes the first assigned reference, then again in each
    /// result, up to [`MAX_DEPTH`] times; a reference left after that stays
    /// as written. A bare `$NAME` is read at every prefix of its name that is
    /// assigned, because the lexer has dropped the quote that may end the
    /// name (`"$S"v` reaches here as `$Sv`). `${NAME}` is read exactly; any
    /// other `${…}` form is left as written. `Err` past [`MAX_READINGS`].
    pub(crate) fn readings(&self, word: &str) -> Result<Vec<String>, UnplaceableWrite> {
        if self.values.is_empty() || !word.contains('$') {
            return Ok(Vec::new());
        }
        let mut done: Vec<String> = Vec::new();
        let mut frontier = vec![word.to_owned()];
        for _ in 0..MAX_DEPTH {
            let mut next = Vec::new();
            for spelling in frontier {
                match self.expand_first(&spelling) {
                    Some(expanded) => next.extend(expanded),
                    None => push_new(&mut done, spelling, word),
                }
                if next.len() + done.len() > MAX_READINGS {
                    return Err(TOO_MANY_READINGS);
                }
            }
            frontier = next;
            if frontier.is_empty() {
                break;
            }
        }
        for spelling in frontier {
            push_new(&mut done, spelling, word);
        }
        Ok(done)
    }

    /// `word` with its first assigned reference replaced by each value, or
    /// `None` when it holds none.
    fn expand_first(&self, word: &str) -> Option<Vec<String>> {
        let mut from = 0;
        while let Some(offset) = word[from..].find('$') {
            let at = from + offset;
            let after = &word[at + 1..];
            let mut out = Vec::new();
            if let Some(braced) = after.strip_prefix('{') {
                if let Some(close) = braced.find('}')
                    && let Some(values) = self.values.get(&braced[..close])
                {
                    let tail = &braced[close + 1..];
                    out.extend(values.iter().map(|v| format!("{}{v}{tail}", &word[..at])));
                }
            } else {
                let run = after
                    .find(|c: char| c != '_' && !c.is_ascii_alphanumeric())
                    .unwrap_or(after.len());
                for len in 1..=run {
                    let Some(values) = self.values.get(&after[..len]) else {
                        continue;
                    };
                    let tail = &after[len..];
                    out.extend(values.iter().map(|v| format!("{}{v}{tail}", &word[..at])));
                }
            }
            if !out.is_empty() {
                return Some(out);
            }
            from = at + 1;
        }
        None
    }

    /// The writes `write` also makes at each reading of its words.
    ///
    /// What: a redirect target is unquoted first ([`dequote`]). A copy's
    /// destination is read, and each name it receives is read too, as the
    /// name it takes inside a directory ([`reading_name`], #13016). A `cd`
    /// and an edit tool's literal path take no reading.
    pub(crate) fn write_readings(
        &self,
        write: &AnchorWrite,
    ) -> Result<Vec<AnchorWrite>, UnplaceableWrite> {
        Ok(match write {
            AnchorWrite::File(raw) => self
                .readings(&dequote(raw))?
                .into_iter()
                .map(AnchorWrite::File)
                .collect(),
            AnchorWrite::Source(word) => map(self.readings(word)?, AnchorWrite::Source),
            AnchorWrite::Delete(word) => map(self.readings(word)?, AnchorWrite::Delete),
            AnchorWrite::IntoUnnamed(dir) => map(self.readings(dir)?, AnchorWrite::IntoUnnamed),
            AnchorWrite::Into {
                dest,
                names,
                dest_too,
                parents,
            } => {
                let dests = self.readings(dest)?;
                let mut all = names.clone();
                for name in names {
                    // #13016: a source reading is judged by the name it takes.
                    let read = self.readings(name)?.into_iter();
                    all.extend(read.map(|r| reading_name(r, *parents)));
                }
                // No dedup before this: `all` keeps one entry per reading.
                let renamed = all.len() > names.len();
                renamed
                    .then(|| dest.clone())
                    .into_iter()
                    .chain(dests)
                    .map(|dest| AnchorWrite::Into {
                        dest,
                        names: all.clone(),
                        dest_too: *dest_too,
                        parents: *parents,
                    })
                    .collect()
            }
            AnchorWrite::DirChange(_) | AnchorWrite::Literal(_) => Vec::new(),
        })
    }
}

/// `writes` with each write followed by the same write at every reading of
/// its words through the command's assignments ([`Assigned::write_readings`]).
///
/// What: returns `writes` unchanged when no written word carries a `$` or the
/// command assigns nothing literal.
pub(super) fn with_assigned_readings(
    command: &str,
    writes: Vec<AnchorWrite>,
) -> Result<Vec<AnchorWrite>, UnplaceableWrite> {
    if !writes.iter().any(carries_a_variable) {
        return Ok(writes);
    }
    let assigned = Assigned::of(command);
    if assigned.is_empty() {
        return Ok(writes);
    }
    let mut out = Vec::with_capacity(writes.len());
    for write in writes {
        let extra = assigned.write_readings(&write)?;
        out.push(write);
        out.extend(extra);
    }
    Ok(out)
}

/// The spellings a write destination of `command` takes through the
/// variables it assigns, for the secret-name rule: each redirect, `sed -i`
/// or `truncate` target and each copy destination or received name, read.
/// The words as written are not included. `Err` past [`MAX_READINGS`], and
/// `Err` when the command assigns a literal value and its writes cannot be
/// placed, as no reading can then be ruled out; the caller refuses either.
/// Test: `an_unplaceable_write_through_an_assigned_variable_is_refused_t8m`,
/// `the_architect_may_not_write_a_secret_name_through_an_unplaceable_variable_write_t8m`.
pub(crate) fn assigned_write_readings(command: &str) -> Result<Vec<String>, UnplaceableWrite> {
    // T8m: the Architect's secret-read path runs without the trust-anchor
    // rule, so an unplaceable write is refused here, not left to that rule.
    let writes = match super::written_writes(command) {
        Ok(writes) => writes,
        Err(what) if !Assigned::of(command).is_empty() => return Err(what),
        Err(_) => return Ok(Vec::new()),
    };
    if !writes.iter().any(carries_a_variable) {
        return Ok(Vec::new());
    }
    let assigned = Assigned::of(command);
    let mut out = Vec::new();
    for write in &writes {
        match write {
            AnchorWrite::File(raw) => out.extend(assigned.readings(&dequote(raw))?),
            AnchorWrite::Into { dest, names, .. } => {
                out.extend(assigned.readings(dest)?);
                for name in names {
                    out.extend(assigned.readings(name)?);
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

/// Whether any word of `write` carries a `$`.
fn carries_a_variable(write: &AnchorWrite) -> bool {
    match write {
        AnchorWrite::File(w)
        | AnchorWrite::Source(w)
        | AnchorWrite::Delete(w)
        | AnchorWrite::IntoUnnamed(w) => w.contains('$'),
        AnchorWrite::Into { dest, names, .. } => {
            dest.contains('$') || names.iter().any(|n| n.contains('$'))
        }
        AnchorWrite::DirChange(_) | AnchorWrite::Literal(_) => false,
    }
}

/// The name a copy source's `reading` takes inside a directory destination
/// (#13016): the whole reading under `cp --parents`, else its basename
/// ([`super::source_name`]). An empty basename (a reading of `/`) is `..`,
/// which the unplaced name rule refuses, as it refuses `.`, `~user` and a glob.
/// Test: `a_variable_source_into_a_mktemp_dest_takes_its_basename_13016`,
/// `a_cp_source_reading_of_slash_is_refused_13016`,
/// `cp_parents_keeps_the_full_reading_13016`.
fn reading_name(reading: String, parents: bool) -> String {
    if parents {
        return reading;
    }
    let name = super::source_name(&reading, false);
    if name.is_empty() {
        "..".to_owned()
    } else {
        name
    }
}

/// `readings` mapped into one [`AnchorWrite`] shape.
fn map(readings: Vec<String>, shape: fn(String) -> AnchorWrite) -> Vec<AnchorWrite> {
    readings.into_iter().map(shape).collect()
}

/// Push `spelling` onto `done` unless it is `word` or already there.
fn push_new(done: &mut Vec<String>, spelling: String, word: &str) {
    if spelling != word && !done.contains(&spelling) {
        done.push(spelling);
    }
}

/// The words of one line: the guard's tokenizer, else `shlex`, else blanks.
fn line_words(line: &str) -> Vec<String> {
    tokenize(line)
        .ok()
        .or_else(|| shlex::split(line))
        .unwrap_or_else(|| line.split_whitespace().map(str::to_owned).collect())
}

/// An assigned value as literal text, or `None` when the guard cannot read it.
///
/// What: unquotes the value ([`dequote`]) and drops trailing `;`, `&`, `|`
/// and `)` a blank split leaves glued. A backtick, a `$(`, a quote or a
/// backslash left after that is not literal. `~`, a glob and a plain `$NAME`
/// or `${NAME}` stay as written: the rules judge them as they judge a word.
fn literal_value(value: &str) -> Option<String> {
    let value = dequote(value.trim_end_matches([';', '&', '|', ')']));
    let opaque = value.contains(['`', '\'', '"', '\\']) || value.contains("$(");
    (!opaque).then_some(value)
}

/// Whether `s` is a shell variable name: `[A-Za-z_][A-Za-z0-9_]*`.
fn is_shell_name(s: &str) -> bool {
    s.chars()
        .next()
        .is_some_and(|c| c == '_' || c.is_ascii_alphabetic())
        && s.chars().all(|c| c == '_' || c.is_ascii_alphanumeric())
}

// #12322: the source of each assigned name, and the unresolved-destination rule.
#[path = "assigned_sources.rs"]
mod sources;
pub(crate) use sources::{mktemp_value, opaque_dest};

#[cfg(test)]
#[path = "assigned_dest_tests.rs"]
mod tests;
