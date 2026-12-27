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
//! A word with more than [`MAX_READINGS`] readings, or with one not finished
//! after [`MAX_DEPTH`] rounds (#13033), is [`TOO_MANY_READINGS`], which the
//! trust-anchor rule refuses; the target of a `cd` or of a wrapper's directory
//! option is then a directory the guard does not know (`assigned_dirs.rs`).
//! Test: `pm_guard_assigned_dest_tests.rs`
//! (`a_variable_destination_resolving_to_an_anchor_is_refused_t8m`,
//! `a_variable_destination_resolving_to_a_secret_name_is_refused_t8m`,
//! `a_variable_destination_inside_a_shell_string_is_refused_t8m`,
//! `an_ordinary_variable_destination_stays_allowed_t8m`).

use std::collections::BTreeMap;

use super::AnchorWrite;
use crate::commands::pm_guard_bash::heredoc::scan_work::{Site, charge};
use crate::commands::pm_guard_bash::shell_lex::{Scope, WrappedCommand, wrapped_command_scoped};
use crate::commands::pm_guard_bash::{
    MAX_SUBSTITUTION_DEPTH, UnplaceableWrite, split_heredoc_bodies, split_shell_segments_raw,
    tokenize,
};
use crate::commands::pm_guard_bash::{body_reading, brace_bodies};
use crate::commands::pm_guard_trust_anchor_paths::{braced_param, dequote};
use crate::commands::pm_guard_work_budget::spend;

/// The most readings one word may take before the guard stops resolving it.
const MAX_READINGS: usize = 64;

/// #13033: the most values one name keeps: enough that a word reading a name
/// at this bound always passes [`MAX_READINGS`], even when one value is the
/// name's own reference.
const MAX_VALUES: usize = MAX_READINGS + 2;

/// #13033: the most names the readings of one copy may give its destinations.
const MAX_COPY_ENTRIES: usize = 16_384;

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
    /// #13020: the values of [`Self::values`] that a real source gives: an
    /// assignment in command position, a `mktemp`, a `for` word. The
    /// command-position reading resolves a name through these.
    sourced: BTreeMap<String, Vec<String>>,
    /// #12322: each assigned name and the kinds of source it has.
    kinds: BTreeMap<String, sources::Kinds>,
    /// #12322 fix round: whether the command defines `mktemp` itself.
    mktemp_shadowed: bool,
    /// #12322 fix round: each name a `mktemp` in `$TMPDIR` assigns, with the
    /// file name it creates there.
    in_tmpdir: Vec<(String, String)>,
    /// #13020: a `PATH=` word appears anywhere in the command.
    path_set: bool,
    /// #13020 ruling (b): this is the base reading, which takes every
    /// `NAME=` word anywhere as a source ([`Self::of_base`]).
    base_mode: bool,
    /// #13020 ruling (b): the base reading of the same command; a name it
    /// cannot resolve stays refused, so the command-position reader only adds
    /// refusals.
    base: Option<Box<Assigned>>,
    /// #13020 fix round 2: the command-position reading could not frame some
    /// of the text, so the base reading alone decides.
    unframed: bool,
    /// #13068: each shell text (the command, or a wrapped string) that binds
    /// `HOME` in the shell running it, so `~` there has no modeled value.
    home_scopes: Vec<String>,
    /// #13033: each `for` name and the script argument (`$@`, `$1`) it takes,
    /// which only [`with_argument_readings`] reads as a value.
    arguments: Vec<(String, String)>,
    /// #13033: which `${…}` forms also stay as written.
    keep: Keep,
    /// #13887: what the lines do to names beyond assigning them.
    unmodeled: unmodeled::Unmodeled,
}

/// #13033: the `${…}` forms other than `${NAME}` that stay as written beside
/// the readings they take, so a rule judges the variable itself too.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Keep {
    /// None.
    #[default]
    Never,
    /// A default form of a name the command gives no value
    /// ([`with_assigned_readings`]): the name may hold any value.
    Unassigned,
    /// Every form ([`with_argument_readings`]).
    Every,
}

impl Assigned {
    /// Every literal `NAME=value` assignment in `command`'s shell text.
    ///
    /// What: reads each line with here-document data bodies blanked, by the
    /// guard's tokenizer, then `shlex`, then blank splitting, so a line no
    /// lexer reads still yields its words. A word counts when it is
    /// `NAME=value` or `NAME+=value` after any leading `(` or `{`; `export`,
    /// `local` and `declare` leave the assignment its own word. `+=` adds the
    /// value appended to each value already seen (`assigned_append.rs` when
    /// there is none). The string a `sh -c`,
    /// `bash -c`, `eval` or `xargs` wrapper runs is read the same way, up to
    /// [`MAX_SUBSTITUTION_DEPTH`] wrappers deep, as the write readers reach its
    /// writes (#13033); they refuse a command nested deeper.
    /// #13020: a name resolves only when both readings resolve it: the one
    /// from assignments in command position ([`Self::add_sources`]), and the
    /// base reading of every word ([`Self::of_base`]), whose values stay
    /// readings too. So the command-position reading only adds refusals.
    pub(crate) fn of(command: &str) -> Self {
        let mut assigned = Self::default();
        assigned.scan(command, 0);
        // #13887: emptied, split, array and looped names. #13941: names unseen
        // code (a sourced file, glob-qualifier code) may change.
        assigned.finish_unmodeled(command);
        // #12322 fix round: a `$TMPDIR` the command sets decides where a
        // default `mktemp` lands, and a `PATH` it sets decides which runs.
        assigned.finish_mktemp();
        // #13020 ruling (b): every base reading stays a reading.
        let mut base = Self::of_base(command);
        if !assigned.unframed {
            base.clear_append_marks();
        }
        for (name, values) in &base.values {
            for value in values {
                push_assigned(&mut assigned.values, name, value.clone(), false);
            }
        }
        assigned.base = Some(Box::new(base));
        assigned
    }

    /// The reading `4e87a5bebb` took (#13020 ruling b): every `NAME=` word
    /// anywhere is a source, a value the guard cannot read marks its name
    /// unreadable, and every `NAME=$(…)` in the raw text is a `mktemp` or
    /// unreadable source.
    /// Test: `no_spelling_base_denies_is_allowed_13020`.
    fn of_base(command: &str) -> Self {
        let mut assigned = Self {
            base_mode: true,
            ..Self::default()
        };
        assigned.scan(command, 0);
        // #13887: emptied, split, array and looped names. #13941: names unseen
        // code (a sourced file, glob-qualifier code) may change.
        assigned.finish_unmodeled(command);
        assigned.finish_mktemp();
        assigned
    }

    /// Add the assignments of `command`, then of each wrapped string in it.
    ///
    /// What: #13068: also records each shell text that binds `HOME`
    /// ([`home::segment`]) in `home_scopes`, and returns whether `command`
    /// binds it in the shell that runs it; an `eval` string runs there too.
    fn scan(&mut self, command: &str, depth: usize) -> bool {
        charge(Site::TextRead, command.len());
        let (text, _) = split_heredoc_bodies(command);
        let mut inners = Vec::new();
        let mut bound = false;
        // #14108: a wrapper in a brace body assigns too.
        for segment in brace_bodies::with_bodies(&text, split_shell_segments_raw(&text)) {
            let (wrapped, scope) = wrapped_command_scoped(segment.trim());
            let unlexable = matches!(wrapped, WrappedCommand::Unlexable);
            let inner = match wrapped {
                WrappedCommand::Inner(inner) => Some(inner),
                _ => None,
            };
            // #13068: whose shell a `HOME` binding in this segment reaches; an
            // unlexable wrapped string binds this text (fail closed).
            match home::segment(segment, inner.as_deref(), &text) {
                home::Binds::Current => bound = true,
                home::Binds::Child => match &inner {
                    Some(inner) => self.home_scopes.push(inner.clone()),
                    None => bound |= unlexable,
                },
                home::Binds::Segment => self.home_scopes.push(segment.to_owned()),
                home::Binds::None => {}
            }
            inners.extend(inner.map(|inner| (inner, scope)));
        }
        let inners_only: Vec<&String> = inners.iter().map(|(inner, _)| inner).collect();
        // #13972: the quotes of the whole text, so a message line is text.
        let live = (!self.base_mode)
            .then(|| unmodeled::live_lines(&text))
            .flatten();
        for line in text.lines() {
            let words = line_words(line);
            spend(words.len() * inners_only.len());
            if self.base_mode {
                self.mark_line_appends(&words);
            }
            // #12322: a wrapper's string is read below, not as one assignment.
            for word in words
                .iter()
                .filter(|w| !inners_only.iter().any(|i| i.trim() == w.trim()))
            {
                self.add(word);
            }
            // #12322: `read`, `for` and the other assigning builtins.
            self.add_line_sources(&words);
            // #13887: `unset`, `local`, arrays, loops and the like.
            let marks = unmodeled::marks_of(live.as_deref(), &text, line, &words);
            self.unmodeled.note(&words, marks.as_deref());
        }
        // #13020: the command-position reading takes its sources from the
        // lexed assignments; the base reading takes every `NAME=$(…)`.
        if self.base_mode {
            self.add_substitutions(&text);
        } else {
            self.add_sources(&text);
        }
        // #13033: the write readers' own bound, past which they refuse.
        if depth < MAX_SUBSTITUTION_DEPTH {
            // T8m: `bash -c 'S=<path>; echo x > "$S"'` assigns inside the string.
            for (inner, scope) in inners {
                // #13068: an `eval` string binds the shell running `command`.
                bound |= self.scan(&inner, depth + 1) && scope != Scope::Child;
            }
        }
        if bound {
            self.home_scopes.push(command.to_owned());
        }
        bound
    }

    /// Record the value of `word` when it is a literal assignment.
    ///
    /// What: any word, wherever it sits, adds its value as a reading, which
    /// can only add a refusal. #13020: in the command-position reading the
    /// sources come from [`Self::add_sources`], and a `PATH` or `TMPDIR` word
    /// anywhere still counts; in the base reading ([`Self::of_base`]) every
    /// word is a source, as `4e87a5bebb` read it.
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
        if self.base_mode {
            self.add_base(name, value, append);
            return;
        }
        let literal = literal_value(value);
        // #13020: these two change which `mktemp` runs and where it writes.
        match (name, &literal) {
            ("PATH", _) => self.path_set = true,
            ("TMPDIR", Some(_)) => self.mark_literal(name),
            ("TMPDIR", None) => self.mark_opaque(name),
            _ => {}
        }
        let Some(value) = literal else {
            return;
        };
        push_assigned(&mut self.values, name, value, append);
    }

    /// Add `value` to `name`'s values, and to its sourced values, unless it
    /// is there already.
    fn push_value(&mut self, name: &str, value: String) {
        push_assigned(&mut self.sourced, name, value.clone(), false);
        push_assigned(&mut self.values, name, value, false);
    }

    /// Whether the command assigns no literal value at all.
    pub(crate) fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// Every spelling `word` takes with assigned values substituted, `word`
    /// itself excluded; empty when `word` holds no assigned variable.
    ///
    /// What: substitutes the first assigned reference, then again in each
    /// result, up to [`MAX_DEPTH`] times. A reference to a name the command
    /// does not assign, or assigns only its own reference, stays as written.
    /// A bare `$NAME` is read at every prefix of its name that is
    /// assigned, because the lexer has dropped the quote that may end the
    /// name (`"$S"v` reaches here as `$Sv`). `${NAME}` is read exactly, and
    /// so are `${NAME:?}` and `${NAME:-word}`, the latter at `word` too
    /// (#13033); any other `${…}` form is left as written. `Err` past
    /// [`MAX_READINGS`], and when a reading can still expand after the last
    /// round (#13033).
    /// Test: `a_reading_past_the_round_limit_is_refused_13033`,
    /// `a_reading_at_the_round_limit_is_finished_13033`.
    pub(crate) fn readings(&self, word: &str) -> Result<Vec<String>, UnplaceableWrite> {
        // #13033: a `${NAME:-word}` default is a reading with nothing assigned.
        if !word.contains('$') || (self.values.is_empty() && !word.contains("${")) {
            return Ok(Vec::new());
        }
        let mut done: Vec<String> = Vec::new();
        let mut frontier = vec![word.to_owned()];
        // #13033: the pass after the last round only finishes readings; one
        // that can still expand there is refused.
        for round in 0..=MAX_DEPTH {
            let mut next = Vec::new();
            for spelling in frontier {
                let finished = self.expand_first(&spelling, &mut next)?;
                if round == MAX_DEPTH && !next.is_empty() {
                    return Err(TOO_MANY_READINGS);
                }
                if finished {
                    push_new(&mut done, spelling, word);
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
        Ok(done)
    }

    /// Push onto `next` `word` with its first assigned reference replaced by
    /// each value, and return whether `word` is itself a finished reading.
    ///
    /// What: #13033: a value that is the reference itself (`echo "T=$T"`)
    /// leaves `word` as it is, so it adds no spelling, and the references
    /// after it are replaced too; so does a form [`Keep`] keeps.
    /// `word` is finished when no reference in it
    /// must be replaced. `Err` as soon as `next` passes [`MAX_READINGS`].
    /// Test: `a_self_reference_stays_as_written_13033`,
    /// `a_word_builds_no_more_readings_than_the_limit_13033`.
    fn expand_first(&self, word: &str, next: &mut Vec<String>) -> Result<bool, UnplaceableWrite> {
        let mut from = 0;
        while let Some(offset) = word[from..].find('$') {
            let at = from + offset;
            let after = &word[at + 1..];
            let (mut read, mut kept) = (false, false);
            // #13033: each reading is counted as it is built.
            let mut put = |value: &str, end: usize| {
                read = true;
                if value == &word[at..end] {
                    kept = true;
                    return Ok(());
                }
                charge(Site::Reading, 1);
                spend(word.len() + value.len());
                next.push(format!("{}{value}{}", &word[..at], &word[end..]));
                if next.len() > MAX_READINGS {
                    return Err(TOO_MANY_READINGS);
                }
                Ok(())
            };
            if let Some(braced) = after.strip_prefix('{') {
                // #13033: `${S:?}` reads as `$S`; `${S:-w}` as `$S` and as `w`.
                if let Some(param) = braced_param(braced) {
                    // `param.len` counts from after the `${`.
                    let end = at + 2 + param.len;
                    let values = self.values.get(param.name);
                    let keep = match self.keep {
                        Keep::Never => false,
                        Keep::Unassigned => param.default.is_some() && values.is_none(),
                        Keep::Every => param.len > param.name.len() + 1,
                    };
                    let values = values.into_iter().flatten();
                    for value in values.map(String::as_str).chain(param.default) {
                        put(value, end)?;
                    }
                    kept |= keep;
                }
            } else {
                let run = after
                    .find(|c: char| c != '_' && !c.is_ascii_alphanumeric())
                    .unwrap_or(after.len());
                spend(run);
                for len in 1..=run {
                    let Some(values) = self.values.get(&after[..len]) else {
                        continue;
                    };
                    for value in values {
                        put(value, at + 1 + len)?;
                    }
                }
            }
            if read && !kept {
                return Ok(false);
            }
            from = at + 1;
        }
        Ok(true)
    }

    /// The writes `write` also makes at each reading of its words.
    ///
    /// What: a redirect target is unquoted first ([`dequote`]). A copy's
    /// destination is read, and each name it receives is read too, as the
    /// name it takes inside a directory ([`reading_name`], #13016). An edit
    /// tool's literal path takes no reading; a `cd` target's are kept in the
    /// same write ([`Self::read_directory`]). #13033: `Err` when
    /// the copy's entries pass [`MAX_COPY_ENTRIES`], before they are built.
    /// Test: `a_copy_builds_a_bounded_number_of_entries_13033`.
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
                let copies = dests.len() + usize::from(renamed);
                // #13033: counted before any entry is built.
                if copies * all.len() > MAX_COPY_ENTRIES {
                    return Err(TOO_MANY_READINGS);
                }
                charge(Site::Reading, copies * all.len());
                let bytes: usize = all.iter().map(|name| 32 + name.len()).sum();
                spend(copies * bytes);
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
            AnchorWrite::DirChange(_)
            | AnchorWrite::ProgramDir { .. }
            | AnchorWrite::Unseen
            | AnchorWrite::Literal(_) => Vec::new(),
        })
    }
}

/// `writes` with each write followed by the same write at every reading of
/// its words through the command's assignments ([`Assigned::write_readings`]).
///
/// What: a default form of a name with no value here is judged as written too
/// ([`Keep::Unassigned`], #13033). Returns `writes` unchanged when no written
/// word carries a `$`, or the command assigns nothing literal and no word
/// carries a `${` (#13033).
pub(super) fn with_assigned_readings(
    command: &str,
    writes: Vec<AnchorWrite>,
) -> Result<Vec<AnchorWrite>, UnplaceableWrite> {
    read_writes(command, writes, false)
}

/// [`with_assigned_readings`] with each script argument a `for` name takes
/// read as one of its values too, and each `${…}` form kept as a reading
/// (#13033): the presence and taint rules judge both as any text.
/// Test: `an_unread_destination_needs_a_grant_13033`.
pub(super) fn with_argument_readings(
    command: &str,
    writes: Vec<AnchorWrite>,
) -> Result<Vec<AnchorWrite>, UnplaceableWrite> {
    read_writes(command, writes, true)
}

/// The shared body of the two readers above.
fn read_writes(
    command: &str,
    writes: Vec<AnchorWrite>,
    arguments: bool,
) -> Result<Vec<AnchorWrite>, UnplaceableWrite> {
    // A command that only moves writes nothing to read.
    let read = |write: &AnchorWrite| carries_a_variable(write) || moves_a_program_home(write);
    if !writes.iter().any(read) || writes.iter().all(AnchorWrite::moves_only) {
        return Ok(writes);
    }
    let mut assigned = Assigned::of(command);
    assigned.keep = Keep::Unassigned;
    if arguments {
        assigned.keep = Keep::Every;
        for (name, value) in std::mem::take(&mut assigned.arguments) {
            push_assigned(&mut assigned.values, &name, value, false);
        }
    }
    // #13033: a `${NAME:-word}` default is a reading with nothing assigned.
    // A directory may expand a name that has no literal value at all.
    let reads = |write: &AnchorWrite| write.moves_only() || carries_a_braced_expansion(write);
    if assigned.is_empty() && !writes.iter().any(reads) {
        return Ok(writes);
    }
    let mut out = Vec::with_capacity(writes.len());
    // #13972 fix round: the last wrapper directory's slot in `out`, and how
    // many of its program's writes are still to come; it counts their
    // readings too.
    let mut wrapper: Option<(usize, usize)> = None;
    for mut write in writes {
        assigned.read_directory(&mut write);
        let extra = match assigned.write_readings(&write) {
            // #14108: unresolved, so with a body read it refuses nothing.
            Err(_) if body_reading::reads_bodies() => Vec::new(),
            extra => extra?,
        };
        if let AnchorWrite::ProgramDir { program, .. } = &write {
            wrapper = Some((out.len(), *program));
        } else if let Some((slot, left)) = wrapper.as_mut().filter(|(_, left)| *left > 0) {
            *left -= 1;
            if let Some(AnchorWrite::ProgramDir { program, .. }) = out.get_mut(*slot) {
                *program += extra.len();
            }
        }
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
    carries(write, "$")
}

/// Whether `write` is a wrapper's directory option under `~`, which a command
/// that binds `HOME` gives a value the guard does not model.
fn moves_a_program_home(write: &AnchorWrite) -> bool {
    matches!(write, AnchorWrite::ProgramDir { dirs, .. }
        if dirs.iter().any(|dir| home::is_tilde_home(dir)))
}

/// Whether any word of `write` carries a `${` (#13033).
fn carries_a_braced_expansion(write: &AnchorWrite) -> bool {
    carries(write, "${")
}

/// Whether any word of `write` contains `text`.
fn carries(write: &AnchorWrite, text: &str) -> bool {
    match write {
        AnchorWrite::File(w)
        | AnchorWrite::Source(w)
        | AnchorWrite::Delete(w)
        | AnchorWrite::IntoUnnamed(w) => w.contains(text),
        AnchorWrite::Into { dest, names, .. } => {
            dest.contains(text) || names.iter().any(|n| n.contains(text))
        }
        AnchorWrite::DirChange(dirs) | AnchorWrite::ProgramDir { dirs, .. } => {
            dirs.iter().any(|w| w.contains(text))
        }
        AnchorWrite::Literal(_) | AnchorWrite::Unseen => false,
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

/// Add `value` to `name`'s slot in `map`, or, with `append`, add it to each
/// value already there, or keep [`append::first_value`] when there is none.
/// #13033: a slot stops at [`MAX_VALUES`], where every
/// word that reads `name` is refused.
/// Test: `a_name_keeps_a_bounded_number_of_values_13033`,
/// `the_value_limit_is_exact_13033`,
/// `an_append_to_a_path_bearing_variable_is_refused_13057`.
fn push_assigned(map: &mut BTreeMap<String, Vec<String>>, name: &str, value: String, append: bool) {
    let slot = map.entry(name.to_owned()).or_default();
    if slot.len() >= MAX_VALUES {
        return;
    }
    let new: Vec<String> = if append && slot.is_empty() {
        vec![append::first_value(name, value)]
    } else if append {
        slot.iter().map(|v| format!("{v}{value}")).collect()
    } else {
        vec![value]
    };
    charge(Site::Reading, new.len());
    spend(new.iter().map(String::len).sum::<usize>() + slot.len());
    for value in new {
        if slot.len() < MAX_VALUES && !slot.contains(&value) {
            slot.push(value);
        }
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

// #13887: shell forms that change a value the readers do not follow.
#[path = "assigned_unmodeled.rs"]
mod unmodeled;
pub(crate) use unmodeled::{UnseenReads, names_read_past, unseen_order};

// #13941: the code of `trap` handlers and alias bodies.
#[path = "assigned_handler.rs"]
mod handler;

// #13941: zsh glob-qualifier code in the raw command text.
#[path = "assigned_qualifier.rs"]
mod qualifier;

// #13941: text that makes zsh read a value as a pattern.
#[path = "assigned_pattern.rs"]
mod pattern;

// #13068: which shell text binds `HOME`.
#[path = "home_binding.rs"]
mod home;

// #12322: the source of each assigned name, and the unresolved-destination rule.
#[path = "assigned_sources.rs"]
mod sources;

// #12322: a name whose first assignment appends to an inherited value.
#[path = "assigned_append.rs"]
mod append;

// The readings of a `cd` target or a wrapper's directory option.
#[path = "assigned_dirs.rs"]
mod directory;

// #13020: the assignments a command makes in command position.
#[path = "assigned_words.rs"]
mod words;
pub(crate) use sources::{mktemp_value, opaque_dest};

#[cfg(test)]
#[path = "assigned_dest_tests.rs"]
mod tests;
